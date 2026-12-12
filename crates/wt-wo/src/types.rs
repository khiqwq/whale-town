//! Core data structures for WhaleTown Work Orders (`WorkOrder`), Receipts (`WoReceipt`),
//! Verdicts (`Verdict`), configuration (`WoConfig`), paths, atomic file writes, and
//! permissive raw-order normalization (`normalize_raw_order`).

use chrono::Local;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wt_protocol::{is_base_resource, BlockCoord, ClientConfig, DEFAULT_GRID_DIM};

/// Engine version identifier written into receipts and lock files.
pub const ENGINE_VERSION: &str = "wt-wo/2.0";

/// Default account lock TTL in seconds (`900` = 15 minutes).
pub const DEFAULT_LOCK_TTL_SEC: u64 = 900;

/// Default maximum consecutive failed attempts before escalating to hub (`2`).
pub const DEFAULT_MAX_FAILED_RUNS: usize = 2;

/// Maximum serialized response character length kept inside step receipt (`6000`).
pub const DEFAULT_RESP_KEEP_CHARS: usize = 6000;

/// Default maximum non-`move` core steps per work order (`3`).
pub const DEFAULT_MAX_NON_MOVE_CORE_STEPS: usize = 3;

/// Default maximum total core steps (including multi-hop `move`) per work order (`6`).
pub const DEFAULT_MAX_TOTAL_CORE_STEPS: usize = 6;

/// Strictly whitelisted top-level keys of a valid [`WorkOrder`].
pub const KNOWN_TOP_FIELDS: &[&str] = &[
    "acct", "budget", "deadline", "do", "id", "note", "post", "pre", "why",
];

/// Strictly whitelisted keys inside `WorkOrder.budget`.
pub const KNOWN_BUDGET_FIELDS: &[&str] = &["coins", "moves", "toll"];

// ============================================================================
// WorkOrder & Budget
// ============================================================================

/// Declared resource/movement budget for a work order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WoBudget {
    pub coins: i64,
    pub toll: i64,
    pub moves: i64,
}

impl WoBudget {
    pub const fn new(coins: i64, toll: i64, moves: i64) -> Self {
        Self { coins, toll, moves }
    }

    pub fn to_map(&self) -> BTreeMap<String, i64> {
        let mut m = BTreeMap::new();
        m.insert("coins".to_string(), self.coins);
        m.insert("toll".to_string(), self.toll);
        m.insert("moves".to_string(), self.moves);
        m
    }
}

/// Canonical strongly-typed Work Order structure.
///
/// Unknown top-level keys are captured into `extra_fields` when deserialized via Serde so that
/// [`crate::lint::lint_order`] can deterministically reject them with `Verdict::Reject` and a
/// clear diagnostic message instead of silently ignoring extra fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkOrder {
    pub id: String,
    pub acct: String,
    /// ISO-8601 timestamp string or epoch seconds (`i64` / `f64`).
    pub deadline: Value,
    pub why: String,
    pub budget: WoBudget,
    #[serde(default)]
    pub pre: Vec<String>,
    #[serde(rename = "do", default)]
    pub steps: Vec<Value>,
    #[serde(default)]
    pub post: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_fields: BTreeMap<String, Value>,
}

impl WorkOrder {
    /// Convert to a `serde_json::Value` for unified linting, hashing, and receipt storage.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

// ============================================================================
// Permissive Normalization (`normalize_raw_order`)
// ============================================================================

/// Normalize a loosely structured LLM/agent work-order JSON before submission or linting:
/// - Converts `{"verb": "move", "to": "3,3"}` (or `{"verb": "move", "args": {"to": "3,3"}}`)
///   into single-key step form `{"move": {"to": "3,3"}}`;
/// - Converts `budget.tc` into `budget.toll` and fills missing `coins`/`toll`/`moves` with `0`;
/// - Normalizes common parameter aliases (`eat.dish`/`quantity`/`src="me"`, `deposit/withdraw`
///   with `resource`+`qty`, `repair` non-large `road_name`, `propagate.resource` case, etc.);
/// - Replaces `null` `pre`/`post` with empty arrays `[]`.
///
/// Unknown top-level fields are intentionally preserved so `lint` will still flag them if passed!
pub fn normalize_raw_order(raw: &Value) -> Value {
    let Some(obj) = raw.as_object() else {
        return raw.clone();
    };
    let mut out = obj.clone();

    // 1. Normalize `budget` (`tc` -> `toll`, default missing `coins`/`toll`/`moves` to 0)
    if let Some(b_val) = out.get("budget").cloned() {
        if let Some(b_obj) = b_val.as_object() {
            let mut nb = b_obj.clone();
            if let Some(tc_val) = nb.remove("tc") {
                if !nb.contains_key("toll") {
                    nb.insert("toll".to_string(), tc_val);
                }
            }
            for k in ["coins", "toll", "moves"] {
                nb.entry(k.to_string()).or_insert_with(|| json!(0));
            }
            out.insert("budget".to_string(), Value::Object(nb));
        }
    }

    // 2. Normalize `pre` and `post` if explicitly null
    for list_key in ["pre", "post"] {
        if matches!(out.get(list_key), Some(Value::Null)) {
            out.insert(list_key.to_string(), json!([]));
        }
    }

    // 3. Normalize `do` step list
    if let Some(do_arr) = out.get("do").and_then(Value::as_array).cloned() {
        let norm_steps: Vec<Value> = do_arr.into_iter().map(normalize_raw_step).collect();
        out.insert("do".to_string(), Value::Array(norm_steps));
    }

    Value::Object(out)
}

fn normalize_raw_step(step: Value) -> Value {
    let Some(mut obj) = step.as_object().cloned() else {
        return step;
    };

    // Convert `{"verb": "move", "to": "3,3"}` or `{"verb": "move", "args": {"to": "3,3"}}`
    // into `{"move": {"to": "3,3"}}`.
    if let Some(verb_name) = obj
        .get("verb")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        obj.remove("verb");
        let args_map = if obj.len() == 1 && obj.get("args").map_or(false, Value::is_object) {
            obj.remove("args")
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default()
        } else {
            obj
        };
        let mut wrapper = Map::new();
        wrapper.insert(verb_name, Value::Object(args_map));
        obj = wrapper;
    }

    if obj.len() != 1 {
        return Value::Object(obj);
    }

    let (verb, raw_args) = obj.into_iter().next().expect("len == 1");
    let args_obj = match raw_args {
        Value::Null => Map::new(),
        Value::Object(m) => m,
        other => {
            let mut wrapper = Map::new();
            wrapper.insert(verb, other);
            return Value::Object(wrapper);
        }
    };

    let norm_args = normalize_verb_args(&verb, args_obj);
    let mut wrapper = Map::new();
    wrapper.insert(verb, Value::Object(norm_args));
    Value::Object(wrapper)
}

/// Normalize verb-specific ergonomic parameter shapes into canonical keys understood by `VerbRegistry`.
pub fn normalize_verb_args(verb: &str, mut args: Map<String, Value>) -> Map<String, Value> {
    match verb {
        "repair" => {
            let is_large = args
                .get("tier")
                .and_then(Value::as_str)
                .map_or(false, |t| t.eq_ignore_ascii_case("large"));
            if !is_large {
                args.remove("road_name");
            }
        }
        "propagate" => {
            if let Some(res) = args.get("resource").and_then(Value::as_str) {
                args.insert(
                    "resource".to_string(),
                    json!(res.trim().to_ascii_uppercase()),
                );
            }
        }
        "eat" => {
            for alias in [
                "dish",
                "dish_code",
                "food_code",
                "code",
                "goods",
                "resource",
            ] {
                if let Some(v) = args.remove(alias) {
                    args.entry("food".to_string()).or_insert(v);
                }
            }
            for alias in ["quality", "quality_tier"] {
                if let Some(v) = args.remove(alias) {
                    args.entry("tier".to_string()).or_insert(v);
                }
            }
            for alias in ["quantity", "count"] {
                if let Some(v) = args.remove(alias) {
                    args.entry("qty".to_string()).or_insert(v);
                }
            }
            for alias in ["grid", "source_grid", "source_grid_id"] {
                if let Some(v) = args.remove(alias) {
                    args.entry("src".to_string()).or_insert(v);
                }
            }
            let drop_src = match args.get("src") {
                Some(Value::Null) => true,
                Some(Value::String(s)) => {
                    let t = s.trim();
                    t.is_empty() || t.eq_ignore_ascii_case("me")
                }
                _ => false,
            };
            if drop_src {
                args.remove("src");
            }
            args.entry("food".to_string())
                .or_insert_with(|| json!("FRUIT"));
            args.entry("qty".to_string()).or_insert_with(|| json!(1));
        }
        "transfer" => {
            rename_if_absent(&mut args, "item_id", "item");
            rename_if_absent(&mut args, "outfit_id", "outfit");
            rename_if_absent(&mut args, "subuser_id", "subuser");
            if args.contains_key("goods") && !args.contains_key("quality") {
                rename_if_absent(&mut args, "tier", "quality");
            }
        }
        "equip" => {
            rename_if_absent(&mut args, "item_id", "item");
            rename_if_absent(&mut args, "outfit_id", "outfit");
        }
        "list" => {
            rename_if_absent(&mut args, "grid_id", "grid");
            rename_if_absent(&mut args, "item_id", "item");
            rename_if_absent(&mut args, "outfit_id", "outfit");
            rename_if_absent(&mut args, "subuser_id", "subuser");
            rename_if_absent(&mut args, "target_grid_id", "target");
            if args
                .get("side")
                .and_then(Value::as_str)
                .map_or(false, |s| s == "SELL_OUTFIT")
                && !args.contains_key("outfit")
            {
                if let Some(s) = args.get("item").and_then(Value::as_str) {
                    if s.starts_with("out_") {
                        let v = args.remove("item").unwrap();
                        args.insert("outfit".to_string(), v);
                    }
                }
            }
        }
        "landmark_config" => {
            rename_if_absent(&mut args, "grid_id", "grid");
            rename_if_absent(&mut args, "artwork_id", "artwork");
            rename_if_absent(&mut args, "notice_text", "notice");
        }
        "build" => {
            rename_if_absent(&mut args, "grid_id", "grid");
            rename_if_absent(&mut args, "source_grid_id", "src");
            rename_if_absent(&mut args, "building_type", "type");
        }
        "warehouse_upgrade" => {
            rename_if_absent(&mut args, "grid_id", "grid");
            rename_if_absent(&mut args, "source_grid_id", "src");
        }
        "dismantle" | "item_repair" | "discard" => {
            rename_if_absent(&mut args, "item_id", "item");
        }
        "deposit" | "withdraw" | "exchange" => {
            rename_if_absent(&mut args, "grid_id", "grid");
            if let (Some(res_str), Some(qty_val)) = (
                args.get("resource")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                args.get("qty").cloned(),
            ) {
                if is_base_resource(&res_str) {
                    let res_lower = res_str.trim().to_ascii_lowercase();
                    args.remove("resource");
                    args.remove("qty");
                    args.insert(res_lower, qty_val);
                }
            }
        }
        "gather_batch_start" => {
            rename_if_absent(&mut args, "count", "batch_count");
            rename_if_absent(&mut args, "grids", "target_grid_ids");
        }
        "expedition_start" => {
            rename_if_absent(&mut args, "benches", "bench");
        }
        _ => {}
    }
    args
}

fn rename_if_absent(map: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(val) = map.remove(from) {
        map.entry(to.to_string()).or_insert(val);
    }
}

// ============================================================================
// Verdict Enum (100% JSON & CLI String Compatible)
// ============================================================================

/// Canonical execution verdict of a Work Order.
///
/// Serializes as a flat uppercase string identical to legacy `wo.py`:
/// `"OK"`, `"DRY_OK"`, `"REJECT"`, `"NOT_EXECUTOR"`, `"LOCKED"`, `"ALREADY_DONE"`,
/// `"ESCALATE"`, `"FAIL_PRE"`, `"DRY_FAIL_PRE"`, `"FAIL_GUARD"`, `"DRY_FAIL_GUARD"`,
/// `"FAIL_EXEC(<CODE>)"`, `"FAIL_POST"`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Verdict {
    Ok,
    DryOk,
    Reject,
    NotExecutor,
    Locked,
    AlreadyDone,
    Escalate,
    FailPre,
    DryFailPre,
    FailGuard,
    DryFailGuard,
    FailExec(String),
    FailPost,
}

impl Verdict {
    pub fn as_str(&self) -> Cow<'static, str> {
        match self {
            Self::Ok => Cow::Borrowed("OK"),
            Self::DryOk => Cow::Borrowed("DRY_OK"),
            Self::Reject => Cow::Borrowed("REJECT"),
            Self::NotExecutor => Cow::Borrowed("NOT_EXECUTOR"),
            Self::Locked => Cow::Borrowed("LOCKED"),
            Self::AlreadyDone => Cow::Borrowed("ALREADY_DONE"),
            Self::Escalate => Cow::Borrowed("ESCALATE"),
            Self::FailPre => Cow::Borrowed("FAIL_PRE"),
            Self::DryFailPre => Cow::Borrowed("DRY_FAIL_PRE"),
            Self::FailGuard => Cow::Borrowed("FAIL_GUARD"),
            Self::DryFailGuard => Cow::Borrowed("DRY_FAIL_GUARD"),
            Self::FailExec(code) => Cow::Owned(format!("FAIL_EXEC({code})")),
            Self::FailPost => Cow::Borrowed("FAIL_POST"),
        }
    }

    /// True if the work order succeeded (`OK` or `DRY_OK`).
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Ok | Self::DryOk)
    }

    /// CLI exit code (`0` = OK/DRY_OK, `2` = REJECT/NOT_EXECUTOR, `1` = business/guard failure).
    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Ok | Self::DryOk => 0,
            Self::Reject | Self::NotExecutor => 2,
            _ => 1,
        }
    }

    /// Whether this verdict counts toward `MAX_FAILED_RUNS` escalation in `.attempts.jsonl`.
    pub const fn counts_as_failure(&self) -> bool {
        matches!(
            self,
            Self::Reject | Self::FailPre | Self::FailGuard | Self::FailExec(_) | Self::FailPost
        )
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

impl FromStr for Verdict {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        match t {
            "OK" => Ok(Self::Ok),
            "DRY_OK" => Ok(Self::DryOk),
            "REJECT" => Ok(Self::Reject),
            "NOT_EXECUTOR" => Ok(Self::NotExecutor),
            "LOCKED" => Ok(Self::Locked),
            "ALREADY_DONE" => Ok(Self::AlreadyDone),
            "ESCALATE" => Ok(Self::Escalate),
            "FAIL_PRE" => Ok(Self::FailPre),
            "DRY_FAIL_PRE" => Ok(Self::DryFailPre),
            "FAIL_GUARD" => Ok(Self::FailGuard),
            "DRY_FAIL_GUARD" => Ok(Self::DryFailGuard),
            "FAIL_POST" => Ok(Self::FailPost),
            other => {
                if let Some(inner) = other
                    .strip_prefix("FAIL_EXEC(")
                    .and_then(|x| x.strip_suffix(')'))
                {
                    return Ok(Self::FailExec(inner.to_string()));
                }
                Err(format!("unknown verdict string {other:?}"))
            }
        }
    }
}

impl Serialize for Verdict {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.as_str())
    }
}

impl<'de> Deserialize<'de> for Verdict {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse::<Verdict>().map_err(serde::de::Error::custom)
    }
}

// ============================================================================
// Receipt & Execution Sub-Records (`state/wo/done/<wo_id>.json`)
// ============================================================================

/// Executor metadata block recorded in every [`WoReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorMeta {
    pub version: String,
    pub pid: u32,
    pub host: String,
}

/// Summary of a declared step in `steps_declared`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeclaredStep {
    pub n: usize,
    pub verb: String,
    pub args: Map<String, Value>,
}

/// Result of evaluating a single `pre` or `post` assertion expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalOutcome {
    pub expr: String,
    /// `Some(true)` / `Some(false)`, or `None` (`null` in JSON) when `UNKNOWN`.
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Per-step HTTP execution trace stored in `WoReceipt.steps`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepExecRecord {
    pub n: usize,
    pub verb: String,
    pub method: String,
    pub path: String,
    pub body: Value,
    pub idempotency_key: String,
    pub tries: usize,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_notice: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exam_file: Option<String>,
}

/// Scalar deltas (`after - before`) recorded in `WoReceipt.deltas`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReceiptDeltas {
    pub coins: Option<i64>,
    pub tc: Option<i64>,
    pub hunger: Option<i64>,
}

/// Post-execution ledger-verified resource usage in `WoReceipt.budget_used`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BudgetUsed {
    pub coins: Option<i64>,
    pub toll: Option<i64>,
    pub moves: usize,
}

/// `/auth/offline/check` pre-sleep check record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SleepCheckRecord {
    pub check: Value,
    pub fails: Vec<String>,
}

/// Outcome of the trailing `sleep` bookend step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepOutcome {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// Complete Work Order execution receipt (`state/wo/done/<wo_id>.json` or `<wo_id>.dry.json`).
///
/// 100% compatible with the legacy `ops/wo.py` JSON schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WoReceipt {
    pub wo_id: String,
    pub acct: Option<String>,
    pub resident_id: Option<String>,
    pub file: Option<String>,
    pub wo: Option<Value>,
    pub wo_sha256: String,
    pub dry_run: bool,
    pub executor: ExecutorMeta,
    pub base_url: String,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub verdict: Verdict,
    pub detail: String,
    pub budget: BTreeMap<String, i64>,
    pub why: Option<Value>,
    #[serde(default)]
    pub steps_declared: Vec<DeclaredStep>,
    #[serde(default)]
    pub lint_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint_errors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
    #[serde(default)]
    pub steps: Vec<StepExecRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_before: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_after: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_notice: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre: Option<Vec<EvalOutcome>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guards: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<Vec<EvalOutcome>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deltas: Option<ReceiptDeltas>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_new: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_used: Option<BudgetUsed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_check: Option<SleepCheckRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep: Option<SleepOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_calls: Option<usize>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Final outcome returned by `WoExecutor::execute_*`, bundling the verdict, CLI summary line,
/// optional receipt path on disk, and structured [`WoReceipt`].
#[derive(Debug, Clone)]
pub struct WoRunResult {
    pub wo_id: String,
    pub verdict: Verdict,
    pub detail: String,
    pub receipt_path: Option<PathBuf>,
    pub receipt: Option<WoReceipt>,
    pub line: String,
}

impl WoRunResult {
    pub const fn is_ok(&self) -> bool {
        self.verdict.is_ok()
    }

    pub const fn exit_code(&self) -> i32 {
        self.verdict.exit_code()
    }
}

// ============================================================================
// Configuration & Paths
// ============================================================================

/// Options controlling static [`crate::lint`] validation.
#[derive(Debug, Clone)]
pub struct LintOptions {
    pub max_non_move_core_steps: usize,
    pub max_total_core_steps: usize,
    pub grid_dim: u8,
    /// Starter warehouse spawn block (defaults to `BlockCoord::center(grid_dim)`, i.e. `"3,3"` for 7×7).
    pub spawn_block: String,
    /// Optional custom post-exempt verbs in addition to the built-in exemption set.
    pub extra_post_exempt_verbs: BTreeSet<String>,
    /// Optional explicit timestamp override (epoch seconds) for deterministic unit tests.
    pub now_epoch_sec: Option<f64>,
}

impl Default for LintOptions {
    fn default() -> Self {
        let grid_dim = DEFAULT_GRID_DIM;
        Self {
            max_non_move_core_steps: DEFAULT_MAX_NON_MOVE_CORE_STEPS,
            max_total_core_steps: DEFAULT_MAX_TOTAL_CORE_STEPS,
            grid_dim,
            spawn_block: BlockCoord::center(grid_dim).to_string(),
            extra_post_exempt_verbs: BTreeSet::new(),
            now_epoch_sec: None,
        }
    }
}

impl LintOptions {
    pub fn with_grid_dim(mut self, grid_dim: u8) -> Self {
        let dim = grid_dim.max(2);
        self.grid_dim = dim;
        self.spawn_block = BlockCoord::center(dim).to_string();
        self
    }

    pub fn with_spawn_block(mut self, block: impl Into<String>) -> Self {
        self.spawn_block = block.into();
        self
    }
}

/// On-disk state directory layout (`state/wo/done`, `state/locks`, `state/exams`, `state/alerts.jsonl`, `state/wo/grid_sales.jsonl`).
#[derive(Debug, Clone)]
pub struct WoPaths {
    pub state_dir: PathBuf,
    pub done_dir: PathBuf,
    pub locks_dir: PathBuf,
    pub exams_dir: PathBuf,
    pub alerts_file: PathBuf,
    pub grid_sales_file: PathBuf,
    pub blocks_cache_file: PathBuf,
}

impl WoPaths {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        let state = state_dir.into();
        let wo_dir = state.join("wo");
        Self {
            done_dir: wo_dir.join("done"),
            locks_dir: state.join("locks"),
            exams_dir: state.join("exams"),
            alerts_file: state.join("alerts.jsonl"),
            grid_sales_file: wo_dir.join("grid_sales.jsonl"),
            blocks_cache_file: state.join("blocks_cache.json"),
            state_dir: state,
        }
    }

    pub fn receipt_path(&self, wo_id: &str, dry_run: bool) -> PathBuf {
        let filename = if dry_run {
            format!("{wo_id}.dry.json")
        } else {
            format!("{wo_id}.json")
        };
        self.done_dir.join(filename)
    }

    pub fn attempts_path(&self, wo_id: &str) -> PathBuf {
        self.done_dir.join(format!("{wo_id}.attempts.jsonl"))
    }

    pub fn lock_path(&self, acct: &str) -> PathBuf {
        self.locks_dir.join(format!("{acct}.lock"))
    }

    pub fn exam_path(&self, wo_id: &str) -> PathBuf {
        self.exams_dir.join(format!("{wo_id}.q.json"))
    }
}

/// Runtime configuration for the Work-Order engine (`lint`, `guards`, `WoExecutor`, `check`).
#[derive(Debug, Clone)]
pub struct WoConfig {
    pub repo_root: PathBuf,
    pub paths: WoPaths,
    pub cred_dir: PathBuf,
    pub client_config: ClientConfig,
    pub lint_options: LintOptions,
    /// Whether `plant` is permitted on public land (`false` by default — private/authorized grids only).
    pub allow_public_farm: bool,
    /// Whether an unread `system_notice` in `/me` is auto-acknowledged via `GET /notices` (`false` by default = interrupt with `FAIL_GUARD`).
    pub auto_ack_system_notice: bool,
    pub lock_ttl_sec: u64,
    pub max_failed_runs: usize,
    pub resp_keep_chars: usize,
}

impl Default for WoConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl WoConfig {
    /// Construct configuration from environment variables (`WO_STATE_DIR`, `WT_CRED_DIR`, `WT_BASE_URL`, `WT_TIMEOUT`, `WO_BACKOFF_SCALE`).
    pub fn from_env() -> Self {
        let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let state_dir = std::env::var("WO_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root.join("state"));
        let cred_dir = std::env::var("WT_CRED_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root.join("credentials"));
        Self {
            repo_root,
            paths: WoPaths::new(state_dir),
            cred_dir,
            client_config: ClientConfig::default(),
            lint_options: LintOptions::default(),
            allow_public_farm: false,
            auto_ack_system_notice: false,
            lock_ttl_sec: DEFAULT_LOCK_TTL_SEC,
            max_failed_runs: DEFAULT_MAX_FAILED_RUNS,
            resp_keep_chars: DEFAULT_RESP_KEEP_CHARS,
        }
    }

    pub fn with_repo_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.repo_root = root.into();
        self
    }

    pub fn with_state_dir(mut self, state_dir: impl Into<PathBuf>) -> Self {
        self.paths = WoPaths::new(state_dir);
        self
    }

    pub fn with_cred_dir(mut self, cred_dir: impl Into<PathBuf>) -> Self {
        self.cred_dir = cred_dir.into();
        self
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.client_config = self.client_config.with_base_url(base_url);
        self
    }

    pub fn with_backoff_scale(mut self, scale: f64) -> Self {
        self.client_config = self.client_config.with_backoff_scale(scale);
        self
    }

    pub fn with_allow_public_farm(mut self, allow: bool) -> Self {
        self.allow_public_farm = allow;
        self
    }

    pub fn with_grid_dim(mut self, grid_dim: u8) -> Self {
        self.lint_options = self.lint_options.with_grid_dim(grid_dim);
        self
    }

    pub fn with_spawn_block(mut self, spawn_block: impl Into<String>) -> Self {
        self.lint_options = self.lint_options.with_spawn_block(spawn_block);
        self
    }

    /// Hard wall-clock bound for one `wo run` execution. Defaults to `WO_RUN_TIMEOUT_SECS`
    /// (seconds, `0` disables) and otherwise scales from the client HTTP timeout (`WT_TIMEOUT`),
    /// leaving room for the retry/backoff budget. Guards against unbounded waits.
    pub fn run_timeout(&self) -> Option<std::time::Duration> {
        if let Ok(raw) = std::env::var("WO_RUN_TIMEOUT_SECS") {
            let secs = raw.trim().parse::<u64>().unwrap_or(0);
            return (secs > 0).then(|| std::time::Duration::from_secs(secs));
        }
        let base = self.client_config.timeout.as_secs_f64();
        (base > 0.0).then(|| std::time::Duration::from_secs_f64(base * 10.0))
    }
}

// ============================================================================
// Formatting, Timestamps & Atomic File Writing Helpers
// ============================================================================

/// Current local ISO-8601 timestamp with seconds precision (e.g. `2026-12-07T01:30:00+08:00`).
pub fn now_iso_seconds() -> String {
    Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Current UNIX epoch timestamp in fractional seconds.
pub fn now_epoch_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

/// Format `path` relative to `repo_root` using forward slashes (`/`) for cross-platform CLI & receipt compatibility.
pub fn format_rel_path(path: &Path, repo_root: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(repo_root) {
        return to_posix_str(rel);
    }
    if let (Ok(abs_p), Ok(abs_r)) = (path.canonicalize(), repo_root.canonicalize()) {
        if let Ok(rel) = abs_p.strip_prefix(&abs_r) {
            return to_posix_str(rel);
        }
    }
    to_posix_str(path)
}

fn to_posix_str(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Format the canonical single-line CLI summary:
/// `<wo_id> | <verdict> | <detail> | <receipt_rel_path>`
pub fn format_summary_line(
    wo_id: &str,
    verdict: &str,
    detail: &str,
    receipt_path: Option<&Path>,
    repo_root: &Path,
) -> String {
    let collapsed: String = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = collapsed.chars().take(240).collect();
    let det_out = if clipped.is_empty() { "-" } else { &clipped };
    let rel_out = match receipt_path {
        Some(p) => format_rel_path(p, repo_root),
        None => "-".to_string(),
    };
    format!("{wo_id} | {verdict} | {det_out} | {rel_out}")
}

/// Thread-safe, crash-safe atomic UTF-8 file writer using `<filename>.tmp.<pid>.<seq>`.
pub fn atomic_write_str(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_str_impl(path, content, false)
}

/// Like [`atomic_write_str`], but restricts the resulting file to owner-only (`0600`) on Unix.
///
/// Used for `mingyue.secrets.json` and `credentials/<slug>.json` so API keys and resident
/// tokens are never group/world readable, matching the documented credential-storage guarantee.
/// On non-Unix platforms this behaves exactly like [`atomic_write_str`].
pub fn atomic_write_private_str(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_str_impl(path, content, true)
}

fn atomic_write_str_impl(path: &Path, content: &str, private: bool) -> std::io::Result<()> {
    #[cfg(not(unix))]
    let _ = private;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("receipt.json");
    let tmp_path = path.with_file_name(format!("{base_name}.tmp.{}.{seq}", std::process::id()));

    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        let _ = f.flush();
    }

    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    }

    let result = match fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(_first_err) => {
            std::thread::sleep(Duration::from_millis(20));
            match fs::rename(&tmp_path, path) {
                Ok(()) => Ok(()),
                Err(_) => {
                    let _ = fs::remove_file(&tmp_path);
                    fs::write(path, content.as_bytes())
                }
            }
        }
    };

    #[cfg(unix)]
    if private && result.is_ok() {
        use std::os::unix::fs::PermissionsExt;
        // Rename preserves the temp file's mode; re-apply after the fallback path and for
        // pre-existing targets so the invariant holds even under unusual umask/ACL setups.
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    result
}

/// Append a single JSON line to a `.jsonl` file, creating parent directories if needed.
/// Swallows OS permission/IO errors softly after best-effort write so telemetry never crashes execution.
pub fn append_jsonl_line(path: &Path, record: &Value) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        if let Ok(line) = serde_json::to_string(record) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_atomic_write_sets_owner_only_permissions_and_preserves_content() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "wt_wo_private_write_{}_{stamp}",
            std::process::id()
        ));
        let path = dir.join("secret.json");
        let payload = r#"{"permanent_token":"tok_secret_value"}"#;

        atomic_write_private_str(&path, payload).expect("private atomic write");
        assert_eq!(fs::read_to_string(&path).unwrap(), payload);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "secret file must be owner-only readable");
        }

        // A second write must keep the restrictive mode (rename replaces the inode).
        atomic_write_private_str(&path, "{}").expect("second private atomic write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
