//! WhaleTown Work-Order Engine (`wt-wo`):
//! - Strict Work-Order schema & permissive `normalize_raw_order` (`types.rs`);
//! - Hand-written zero-dependency AST assertion parser & extensible `Snapshot` evaluator (`expr.rs`);
//! - Static validator `lint` over all 74 `wt-protocol` verbs & block state machine (`lint.rs`);
//! - Pluggable `GuardPipeline` (`GuardRule` + `GuardRegistry`) with 6 bug-fixed safety guards (`guards.rs`);
//! - Cross-platform atomic account file lock with 64-bit safe FFI PID liveness detection (`lock.rs`);
//! - Async `WoExecutor`, offline receipt verifier `check_receipt`, and CLI helpers (`exec.rs`, `check.rs`).

pub mod check;
pub mod exam_state;
pub mod exec;
pub mod expr;
pub mod guards;
pub mod lint;
pub mod lock;
pub mod types;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use check::{
    check_receipt, format_verbs_table, run_cli_check, run_cli_lint, run_cli_run, run_cli_verbs,
    CheckReport, CheckVerdict, CLI_EXIT_REJECT,
};
pub use exam_state::{
    corrupt_path, expires_at, hash_ok, is_live, is_unfinished, prev_path, recover_at_startup,
    stamp_hash, RecoveryStats, STATE_ANSWERED, STATE_OPEN, STATE_RECOVERY,
};
pub use exec::{sha256_hex, WoEventCallback, WoExecutor};
pub use expr::{
    evaluate_assertion, is_known_namespace, parse_grid_entry, parse_listing_entry,
    parse_merchant_entry, parse_plot_entry, parse_subuser_entry, register_custom_namespace,
    registered_namespaces, resolve_path, AttrPath, BinOp, CompOp, CompareExpr, CompiledAssertion,
    EvalValue, Expr, ExprError, FuncKind, GridSnapshot, ListingSnapshot, Literal, MeSnapshot,
    MerchantSnapshot, PathSeg, SeedSnapshot, Snapshot, SnapshotSection, UnaryOp,
    BUILTIN_NAMESPACES,
};
pub use guards::{
    check_sleep_guard, find_unclaimed_payment, global_guard_registry, load_used_payment_events,
    record_grid_sale, register_custom_guard, CoinBudgetGuard, GuardContext, GuardPipeline,
    GuardRegistry, GuardRule, LandSaleGuard, MoveTollHungerGuard, SeedAndFarmGuard, SleepingGuard,
    TradeAndMerchantGuard,
};
pub use lint::{
    evidence_re, lint_json, lint_order, lint_with_registry, LintReport, LintStep, ReferencedIds,
    POST_EXEMPT_VERBS,
};
pub use lock::{
    acquire_account_lock, current_hostname, is_lock_holder_alive, is_pid_alive, reap_stale_locks,
    AccountLockGuard, LockHeldError, LockInfo,
};
pub use types::{
    append_jsonl_line, atomic_write_private_str, atomic_write_str, format_rel_path,
    format_summary_line, normalize_raw_order, normalize_verb_args, now_epoch_f64, now_iso_seconds,
    BudgetUsed, DeclaredStep, EvalOutcome, ExecutorMeta, LintOptions, ReceiptDeltas,
    SleepCheckRecord, SleepOutcome, StepExecRecord, Verdict, WoBudget, WoConfig, WoPaths,
    WoReceipt, WoRunResult, WorkOrder, DEFAULT_LOCK_TTL_SEC, DEFAULT_MAX_FAILED_RUNS,
    DEFAULT_MAX_NON_MOVE_CORE_STEPS, DEFAULT_MAX_TOTAL_CORE_STEPS, DEFAULT_RESP_KEEP_CHARS,
    ENGINE_VERSION, KNOWN_BUDGET_FIELDS, KNOWN_TOP_FIELDS,
};
