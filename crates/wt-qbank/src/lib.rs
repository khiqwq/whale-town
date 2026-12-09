//! `wt-qbank`: Zero-external-IO, high-hit-rate deterministic WhaleTown exam solver engine.
//!
//! Architecture highlights:
//! - **Header/Footer Sanitizer (`header`)**: `strip_exam_header` strips `【饥饿断线重连核验】...30...：`,
//!   `【技能考核 · ... Lv.X（第 1/2 题）】`, `【高难勘探考核】...14~35...45 秒...` and trailing pure-number
//!   format hints before any numeric regex runs, eliminating the P0 revive-question `"1"` bug.
//! - **11 Core Deterministic Solvers + Live Corpus Bonus Solvers**:
//!   1. `solve_lcm` — ship/shuttle periodic & staggered rendezvous
//!   2. `solve_snail` — mine elevator / snail climbing well
//!   3. `solve_bundle` — buy-M-get-K-free (paid count vs total `鲸币`/`金币`/`元` vs budget max items)
//!   4. `solve_profit` — merchant net profit (buy/sell context, fees, spoilage, tax, round-trip, multi-stage)
//!   5. `solve_shop` — threshold full-reduction (`满 X 减 Y` strict check), discount stacking & 2-plan checkout
//!   6. `solve_incl_excl` — 2-set & 3-set inclusion-exclusion (`至少一种`/`都`/`都不`/`只 A 不 B`/`恰有一种`)
//!   7. `solve_logs` — ledger/log odd/even & CJK length filtering + positive/negative offset with negation guard
//!   8. `solve_truth` — exhaustive truth-table solver (`甲乙丙丁`, port captains, knights/knaves, implications)
//!   9. `solve_bin_packing` — truck capacity, FFD + exact branch-and-bound bin packing, constrained ship knapsack
//!   10. `solve_reverse` — backward induction (doubling/multiplying +/- N, halving, algae, tiered price reverse)
//!   11. `solve_tiered_fee` — tiered warehouse storage, port berth rules, parking/express step fees & brackets
//! - **Extensible Thread-Safe `SolverRegistry`**: Register custom deterministic solvers at runtime via
//!   `register_custom_solver` without touching core dispatch logic.
//! - **Auxiliary Tools**: `annotate_hanzi_counts`, `solve_onboarding_stage3`, and `solve_batch` (v1.5 batch mining).

pub mod header;
pub mod solvers_logic;
pub mod solvers_math;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use header::{
    annotate_hanzi_counts, count_hanzi, extract_f64s, extract_u64s, format_number, parse_cn_or_int,
    parse_discount_token, solve_onboarding_stage3, strip_exam_header, strip_header_only,
    IntoStorageNote, DEFAULT_CONFIRM_PHRASE, DEFAULT_STORAGE_PLAN,
};
pub use solvers_logic::{
    min_bins_exact_or_ffd, solve_bin_packing, solve_extra_logic, solve_logs, solve_truth,
};
pub use solvers_math::{
    gcd, lcm, solve_bundle, solve_extra_math, solve_incl_excl, solve_lcm, solve_profit,
    solve_reverse, solve_shop, solve_snail, solve_tiered_fee,
};

use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

/// Signature for a deterministic single-question solver function.
pub type SolverFn = fn(&str) -> Option<String>;

#[derive(Clone)]
struct RegisteredSolver {
    name: String,
    func: SolverFn,
}

/// Thread-safe, runtime-extensible deterministic solver registry.
pub struct SolverRegistry {
    custom_high_priority: RwLock<Vec<RegisteredSolver>>,
    builtin: Vec<RegisteredSolver>,
}

impl SolverRegistry {
    /// Construct a new `SolverRegistry` pre-loaded with all 11 core solvers in optimal specificity order
    /// (`logs`, `truth`, `lcm`, `snail`, `bundle`, `incl_excl`, `bin_packing`, `reverse`, `profit`,
    /// `tiered_fee`, `shop`). This is the complete set: the list ends at `shop`, nothing follows.
    pub fn new_builtin() -> Self {
        let builtin = vec![
            RegisteredSolver {
                name: "logs".to_string(),
                func: solve_logs,
            },
            RegisteredSolver {
                name: "truth".to_string(),
                func: solve_truth,
            },
            RegisteredSolver {
                name: "lcm".to_string(),
                func: solve_lcm,
            },
            RegisteredSolver {
                name: "snail".to_string(),
                func: solve_snail,
            },
            RegisteredSolver {
                name: "bundle".to_string(),
                func: solve_bundle,
            },
            RegisteredSolver {
                name: "incl_excl".to_string(),
                func: solve_incl_excl,
            },
            RegisteredSolver {
                name: "bin_packing".to_string(),
                func: solve_bin_packing,
            },
            RegisteredSolver {
                name: "reverse".to_string(),
                func: solve_reverse,
            },
            RegisteredSolver {
                name: "profit".to_string(),
                func: solve_profit,
            },
            RegisteredSolver {
                name: "tiered_fee".to_string(),
                func: solve_tiered_fee,
            },
            RegisteredSolver {
                name: "shop".to_string(),
                func: solve_shop,
            },
        ];
        Self {
            custom_high_priority: RwLock::new(Vec::new()),
            builtin,
        }
    }

    /// Register a custom deterministic solver evaluated before built-in solvers.
    pub fn register(&self, name: impl Into<String>, func: SolverFn) {
        let mut guard = self
            .custom_high_priority
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.push(RegisteredSolver {
            name: name.into(),
            func,
        });
    }

    /// Attempt to deterministically solve `prompt`, returning `(answer, solver_kind)` on hit.
    pub fn solve_with_kind(&self, prompt: &str) -> Option<(String, String)> {
        if prompt.trim().is_empty() {
            return None;
        }
        {
            let custom = self
                .custom_high_priority
                .read()
                .unwrap_or_else(|e| e.into_inner());
            for entry in custom.iter() {
                if let Some(ans) = (entry.func)(prompt) {
                    let trimmed = ans.trim().to_string();
                    if !trimmed.is_empty() {
                        return Some((trimmed, entry.name.clone()));
                    }
                }
            }
        }

        // High-specificity structural solvers (Python code fence, warehouse taxloss rollback, permutation, shipping graph)
        if let Some((ans, kind)) = solve_extra_logic(prompt) {
            let trimmed = ans.trim().to_string();
            if !trimmed.is_empty() {
                return Some((trimmed, kind.to_string()));
            }
        }

        // Core 11 solver families
        for entry in &self.builtin {
            if let Some(ans) = (entry.func)(prompt) {
                let trimmed = ans.trim().to_string();
                if !trimmed.is_empty() {
                    return Some((trimmed, entry.name.clone()));
                }
            }
        }

        // Bonus closed-form math templates (sum-diff, wood sawing, harmonic speed, CRT, Nim, etc.)
        if let Some((ans, kind)) = solve_extra_math(prompt) {
            let trimmed = ans.trim().to_string();
            if !trimmed.is_empty() {
                return Some((trimmed, kind.to_string()));
            }
        }

        None
    }

    /// Attempt to deterministically solve `prompt`, returning `Some(answer)` or `None` (fallback to LLM).
    pub fn solve(&self, prompt: &str) -> Option<String> {
        self.solve_with_kind(prompt).map(|(ans, _)| ans)
    }
}

/// Global singleton `SolverRegistry`.
pub fn global_solver_registry() -> &'static SolverRegistry {
    static REGISTRY: OnceLock<SolverRegistry> = OnceLock::new();
    REGISTRY.get_or_init(SolverRegistry::new_builtin)
}

/// Register a custom deterministic solver into the global `SolverRegistry`.
pub fn register_custom_solver(name: impl Into<String>, func: SolverFn) {
    global_solver_registry().register(name, func);
}

/// Solve a single WhaleTown exam prompt deterministically, returning `(answer, solver_kind)`.
pub fn solve_with_kind(prompt: &str) -> Option<(String, String)> {
    global_solver_registry().solve_with_kind(prompt)
}

/// Solve a single WhaleTown exam prompt deterministically, returning `Some(answer)` or `None`.
pub fn solve(prompt: &str) -> Option<String> {
    global_solver_registry().solve(prompt)
}

/// Solve multiple WhaleTown v1.5 batch-gather exam prompts simultaneously (`node_or_qid -> prompt`).
/// Preserves deterministic key ordering via `BTreeMap`.
pub fn solve_batch(questions: &BTreeMap<String, String>) -> BTreeMap<String, Option<String>> {
    let reg = global_solver_registry();
    questions
        .iter()
        .map(|(qid, prompt)| (qid.clone(), reg.solve(prompt)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;

    #[test]
    fn test_strip_exam_header_eliminates_banner_digits_and_revive_snail_bug() {
        // Exact P0 bug reproduction (`my80` hunger reconnect verification with `30` in header!)
        let revive_inline = "【饥饿断线重连核验】居民因长期饥饿陷入休眠，答对本题后立即恢复上线并补发 30 点保底饱食度：一台矿井升降机从深 50 米的井底启动，白天向上爬升 8 米，夜间检修滑落 4 米。请问第几天白天能升到井口？（仅填阿拉伯整数）";
        let cleaned = strip_exam_header(revive_inline);
        assert_eq!(
            cleaned,
            "一台矿井升降机从深 50 米的井底启动，白天向上爬升 8 米，夜间检修滑落 4 米。请问第几天白天能升到井口？"
        );
        // Old qbank extracted [30, 50, 8] -> up(50) >= depth(30) -> "1" (WRONG!).
        // New qbank strips header first -> depth=50, up=8, down=4 -> 1 + ceil((50-8)/4) = 12!
        assert_eq!(solve_snail(revive_inline).as_deref(), Some("12"));
        assert_eq!(solve(revive_inline).as_deref(), Some("12"));

        // Multi-line skill exam banner (`Lv.3（第 1/2 题）`)
        let skill_banner = "【技能考核 · 采掘 Lv.3（第 1/2 题）】请解答以下问题：\n一只蜗牛在深 23 米的井底，白天向上爬 5 米，晚上滑下 2 米。第几天爬出井口？（请仅提交最终答案）";
        assert_eq!(solve_snail(skill_banner).as_deref(), Some("7"));

        // High-difficulty gather banner (`收获 14~35...45 秒`)
        let gather_banner = "【高难勘探考核】答对可收获 14~35 单位矿产，限时 45 秒作答：\n甲船每隔 6 天停靠一次鲸湾港，乙船每隔 8 天停靠一次鲸湾港。若两船在第 3 天同时停靠，下一次同时停靠是第几天？只需回答最终阿拉伯整数。";
        assert_eq!(solve_lcm(gather_banner).as_deref(), Some("27"));
    }

    #[test]
    fn test_strip_header_only_multiline_banner_colon_slices_from_first_line() {
        // Regression: `find_banner_colon(first_line_rest)` returns an offset into
        // `first_line_rest`, but the old code sliced `after_bracket` with it. Reaching this
        // branch needs a mid-line colon on line 1 (a colon at end-of-line is handled earlier).
        // Correct behavior: drop every banner prefix up to and including that colon on line 1,
        // and keep the question body on the following lines.
        let mid_colon = "【考核】说明：限时 45 秒\n一台矿井升降机从深 50 米的井底启动，白天向上爬升 8 米，夜间检修滑落 4 米。请问第几天白天能升到井口？";
        let body = "一台矿井升降机从深 50 米的井底启动，白天向上爬升 8 米，夜间检修滑落 4 米。请问第几天白天能升到井口？";
        // Old code returned "限时\n" + body here: the byte offset into `first_line_rest`
        // (9) was applied to `after_bracket`, cutting `说明：` and then re-exposing the
        // already-consumed rest of line 1.
        assert_eq!(strip_header_only(mid_colon), "限时 45 秒");
        assert_eq!(strip_header_only(mid_colon).lines().count(), 1);

        // Colon at end of line 1 takes the earlier branch and yields the full body.
        let end_colon = "【考核】说明：限时 45 秒：\n一台矿井升降机从深 50 米的井底启动，白天向上爬升 8 米，夜间检修滑落 4 米。请问第几天白天能升到井口？";
        assert_eq!(strip_header_only(end_colon), body);

        // Single-line banner colon path (no newline) was already correct; keep it pinned.
        let single = "【勘探说明】答对可收获 14~35 单位矿产：一台矿井升降机从深 50 米的井底启动。";
        assert_eq!(
            strip_header_only(single),
            "一台矿井升降机从深 50 米的井底启动。"
        );
    }

    #[test]
    fn test_strip_header_only_normalizes_crlf_and_escaped_newline() {
        // Fast path: already-clean prompt is returned unchanged.
        let clean = "【考核】一台矿井升降机从深 50 米的井底启动。";
        assert_eq!(
            strip_header_only(clean),
            "一台矿井升降机从深 50 米的井底启动。"
        );
        // Slow path: CRLF banner line must still be peeled like a plain `\n` banner.
        let crlf = "【技能考核】请解答：\r\n一只蜗牛在深 23 米的井底。";
        assert_eq!(strip_header_only(crlf), "一只蜗牛在深 23 米的井底。");
        // Slow path: literal escaped `\n` must still become a real newline before peeling.
        let escaped = "【技能考核】请解答：\\n一只蜗牛在深 23 米的井底。";
        assert_eq!(strip_header_only(escaped), "一只蜗牛在深 23 米的井底。");
    }

    #[test]
    fn test_1_solve_lcm_standard_and_staggered() {
        let p1 = "甲班车每隔 4 小时发车一次，乙班车每隔 6 小时发车一次，丙班车每隔 10 小时发车一次。若三车在第 2 小时同时发车，下一次同时发车是第几小时？";
        assert_eq!(solve_lcm(p1).as_deref(), Some("62"));

        let staggered = "【港口船期统筹】鲸湾港有两艘定期货轮：甲轮自第 2 天起每 5 天停靠一次（即第 2、7、12…天），乙轮自第 4 天起每 7 天停靠一次（即第 4、11、18…天）。请问在第 10 天之后，两轮最早在哪一天同日停靠？";
        //甲: 2,7,12,17,22,27,32; 乙: 4,11,18,25,32 -> 32!
        assert_eq!(solve_lcm(staggered).as_deref(), Some("32"));
    }

    #[test]
    fn test_1b_solve_lcm_staggered_uses_crt_for_large_coprime_periods() {
        // Two coprime schedules whose first common day is ~1.23e11. A day-by-day
        // scan would effectively hang; CRT must jump straight to the answer.
        let p1 = 1_000_003u64;
        let p2 = 999_983u64;
        let expected = 123_456_789_012u64;
        let prompt = format!(
            "甲轮自第 {} 天起每 {} 天停靠一次，乙轮自第 {} 天起每 {} 天停靠一次。请问在第 1 天之后，两轮最早在哪一天同日停靠？",
            expected % p1,
            p1,
            expected % p2,
            p2
        );
        assert_eq!(
            solve_lcm(&prompt).as_deref(),
            Some(expected.to_string().as_str())
        );
    }

    #[test]
    fn test_1c_solve_lcm_accepts_mixed_interval_wording() {
        // Real prompts may say `每隔 6 天` for one ship and `每 8 天` for another;
        // both schedules must still be collected in a single pass.
        let mixed = "甲船每隔 6 天停靠一次鲸湾港，乙船每 8 天停靠一次鲸湾港。若两船在第 3 天同时停靠，下一次同时停靠是第几天？";
        assert_eq!(solve_lcm(mixed).as_deref(), Some("27"));
    }

    #[test]
    fn test_2_solve_snail_edge_cases() {
        // Reaches top on Day 1 without slipping
        let one_day = "一只青蛙在井深 6 米的井底，白天向上爬 8 米，晚上下滑 3 米，第几天能到井口？";
        assert_eq!(solve_snail(one_day).as_deref(), Some("1"));

        // Exact boundary on final day: depth=10, up=4, down=2 -> D1:4->2, D2:6->4, D3:8->6, D4:10 (done!)
        let exact = "深 10 米的矿井，升降机白天上升 4 米，夜间滑落 2 米，请问第几天升到井口？";
        assert_eq!(solve_snail(exact).as_deref(), Some("4"));
    }

    #[test]
    fn test_3_solve_bundle_paid_units_vs_whale_coins_vs_budget() {
        // Asks for PAID ITEM COUNT ("需要付钱购买的件数") -> 23 items in buy-3-get-1 (group=4): 5*3 + 3 = 18
        let ask_units = "集市促销“买 3 送 1”，每串烤鱼单价 12 鲸币。居民一共拿了 23 串烤鱼，请问其中需要付钱购买的件数是多少？";
        assert_eq!(solve_bundle(ask_units).as_deref(), Some("18"));

        // Asks for WHALE COINS PAID ("实际支付了多少鲸币") -> 18 * 12 = 216 (fixes old `鲸币` bug!)
        let ask_coins = "集市促销“买 3 送 1”，每串烤鱼单价 12 鲸币。居民一共拿了 23 串烤鱼，请问实际支付了多少鲸币？";
        assert_eq!(solve_bundle(ask_coins).as_deref(), Some("216"));

        // Asks for MAX ITEMS given budget ("带了 100 鲸币，最多能拿多少份")
        // price=10 => can pay for 10 items; buy 4 get 1 => floor(10/4)*1 = 2 free => 12 total!
        let ask_max = "面包房推出买 4 送 1 活动，每份面包单价 10 鲸币。居民手头带了 100 鲸币，最多能拿多少份面包？";
        assert_eq!(solve_bundle(ask_max).as_deref(), Some("12"));

        // Merchant trick: cancels buy-get-free, switches to half-price
        let trick = "原本买二送一，老板临时宣布今天不搞买赠，全场原价 20 鲸币的果干一律半价，居民买了 6 斤，应付多少鲸币？";
        assert_eq!(solve_bundle(trick).as_deref(), Some("60"));
    }

    #[test]
    fn test_4_solve_profit_spoilage_road_fee_and_tax() {
        // Buy 50 @ 12 (=600), road fee 40, soggy/scrapped 5 (45 left), sell @ 20 (=900), 10% tax (=90)
        // Net = 900 - 90 - 600 - 40 = 170
        let soggy_tax = "【行商考核】某商人在产地以每份 12 鲸币购入 50 份海盐，花 40 鲸币路费运往中心港；途中受潮报废 5 份，其余按每份 20 鲸币全部售出，集市按销售额征收 10% 交易税。请问这趟跑商净利润是多少鲸币？";
        assert_eq!(solve_profit(soggy_tax).as_deref(), Some("170"));

        // Reverse clause order (`买了 30 箱...每箱 15 鲸币`) + port fee
        let bought_first = "行商买了 30 箱木材，进价每箱 15 鲸币，支付运费 25 鲸币，途中损耗 2 箱后，以每箱 25 鲸币全部卖出，净赚多少鲸币？";
        // rev = 28 * 25 = 700; cost = 30 * 15 + 25 = 475; net = 225
        assert_eq!(solve_profit(bought_first).as_deref(), Some("225"));

        // Multi-stage clearance sale
        let multistage = "服装店以每件 100 元购入 200 件风衣，先以每件 220 元卖出 130 件，随后换季打七五折卖出 50 件，最后剩余 20 件以每件 90 元清仓，请问总净利润是多少元？";
        // cost = 20000; rev = 130*220 (28600) + 50*165 (8250) + 20*90 (1800) = 38650; profit = 18650
        assert_eq!(solve_profit(multistage).as_deref(), Some("18650"));
    }

    #[test]
    fn test_5_solve_shop_threshold_not_met_and_discount_stacking() {
        // Subtotal = 3*30 + 2*45 = 180 < 200 threshold -> MUST NOT subtract 40!
        let below_thr = "集市活动“满 200 减 40”。居民购买了 3 份小麦（单价 30 鲸币）和 2 份浆果（单价 45 鲸币），实际需支付多少鲸币？";
        assert_eq!(solve_shop(below_thr).as_deref(), Some("180"));

        // Subtotal = 4*30 + 2*55 = 230 >= 200 -> 230 - 40 = 190
        let above_thr = "集市活动“满 200 减 40”。居民购买了 4 份小麦（单价 30 鲸币）和 2 份鱼干（单价 55 鲸币），实际需支付多少鲸币？";
        assert_eq!(solve_shop(above_thr).as_deref(), Some("190"));

        // Discount first (`打八折`), then `折后满 200 减 30`:
        // Subtotal = 300 -> *0.8 = 240 >= 200 -> 240 - 30 = 210
        let stack_hit = "庆典期间全场先打八折，折后满 200 鲸币立减 30 鲸币。居民选购了 6 份矿石（单价 50 鲸币），实付多少鲸币？";
        assert_eq!(solve_shop(stack_hit).as_deref(), Some("210"));

        // Subtotal = 240 -> *0.8 = 192 < 200 -> stays 192!
        let stack_miss = "庆典期间全场先打八折，折后满 200 鲸币立减 30 鲸币。居民选购了 6 份木材（单价 40 鲸币），实付多少鲸币？";
        assert_eq!(solve_shop(stack_miss).as_deref(), Some("192"));

        // Two-plan non-stacking member comparison
        let two_plan = "集市结账两项优惠不可叠加：方案一为单笔满 300 鲸币立减 70 鲸币；方案二为会员全单八折。阿明是集市会员，本次选购商品标价合计 320 鲸币，他最少支付多少鲸币？";
        // plan1 = 250, plan2 = 256 -> min = 250
        assert_eq!(solve_shop(two_plan).as_deref(), Some("250"));

        // Category-split full reduction (`日用品不参与满300减45，仅享会员九折`) + member 90% + 20 voucher
        let split_cart = "某连锁超市黑卡会员享有“全场商品折上九折”权益。周末促销期间，超市先推出“生鲜类满300元立减45元”（可叠加会员九折，先满减后再打九折）。李女士选购了原价365元的生鲜礼盒和原价160元的日用品（日用品不参与满300减45，仅享会员九折）。结算时李女士还使用了一张20元无门槛代金券抵扣现金。她最终实付多少元？";
        // (365 - 45) * 0.9 + 160 * 0.9 - 20 = 288 + 144 - 20 = 412
        assert_eq!(solve_shop(split_cart).as_deref(), Some("412"));
        assert_eq!(solve(split_cart).as_deref(), Some("412"));
    }

    #[test]
    fn test_6_solve_incl_excl_all_five_query_modes_and_three_sets() {
        // Total=50, A(鲸木料)=28, B(船帆布)=24, neither=8 => union=42, both=10, onlyA=18, onlyB=14, exact1=32
        let base = "商会有 50 名行商，其中 28 人经营鲸木料，24 人经营船帆布，还有 8 人既不经营鲸木料也不经营船帆布。";
        assert_eq!(
            solve_incl_excl(&format!("{base}请问同时经营这两种货物的有多少人？")).as_deref(),
            Some("10")
        );
        assert_eq!(
            solve_incl_excl(&format!("{base}请问至少经营其中一种货物的有多少人？")).as_deref(),
            Some("42")
        );
        assert_eq!(
            solve_incl_excl(&format!("{base}请问只经营鲸木料而不经营船帆布的有多少人？"))
                .as_deref(),
            Some("18")
        );
        assert_eq!(
            solve_incl_excl(&format!("{base}请问只经营船帆布而不经营鲸木料的有多少人？"))
                .as_deref(),
            Some("14")
        );
        assert_eq!(
            solve_incl_excl(&format!("{base}请问恰好经营其中一种货物的有多少人？")).as_deref(),
            Some("32")
        );

        // Given both, ask neither:
        let ask_neither = "共有 40 户居民，会捕鱼的有 22 户，会造船的有 19 户，同时会捕鱼和造船的有 7 户。请问两样都不会的有多少户？";
        // union = 22 + 19 - 7 = 34 => neither = 6
        assert_eq!(solve_incl_excl(ask_neither).as_deref(), Some("6"));

        // Three-set inclusion-exclusion:
        let three = "公会有 60 人，参加采矿的有 30 人，参加伐木的有 28 人，参加钓鱼的有 25 人，同时参加采矿和伐木的有 12 人，同时参加伐木和钓鱼的有 10 人，同时参加采矿和钓鱼的有 9 人，三项都参加的有 4 人。请问三项都不参加的有多少人？";
        // union = (30+28+25) - (12+10+9) + 4 = 83 - 31 + 4 = 56 => none = 4
        assert_eq!(solve_incl_excl(three).as_deref(), Some("4"));
    }

    #[test]
    fn test_6c_incl_excl_survey_usage_wording() {
        // Live `state/exams` wording: the set verb is `使用`, and the population
        // is introduced with `共访问了80名用户` instead of `共有 80 人`.
        // union = 80 - 6 = 74; both = 52 + 46 - 74 = 24; only A = 52 - 24 = 28.
        let prompt = "某市场调研共访问了80名用户。统计显示，使用甲软件的有52人，使用乙软件的有46人，这两款软件都不使用的有6人。请问只使用甲软件而不使用乙软件的用户有多少人？只需回答阿拉伯数字。";
        assert_eq!(solve_incl_excl(prompt).as_deref(), Some("28"));
        assert_eq!(solve(prompt).as_deref(), Some("28"));

        // Count-before-verb variant must keep working too.
        let variant = "共调查了 50 名用户，其中 30 人使用甲软件，25 人使用乙软件，5 人两种都不使用。请问只使用甲软件而不使用乙软件的有多少人？";
        // union = 45; both = 30 + 25 - 45 = 10; only A = 30 - 10 = 20.
        assert_eq!(solve_incl_excl(variant).as_deref(), Some("20"));
    }

    #[test]
    fn test_6b_incl_excl_clerical_note_multibyte_prefix_does_not_panic() {
        // The 24-byte lookback before `误将一位` used to slice through a CJK
        // code point when ASCII and Chinese text were mixed in the prefix.
        let prompt = "商会有 50 名行商，其中 28 人经营鲸木料，24 人经营船帆布，还有 8 人既不经营鲸木料也不经营船帆布。船帆布名录甲乙丙丁戊己庚辛A误将一位（他从未去过南洋）列入，应将其剔除。请问同时经营这两种货物的有多少人？";
        // B is corrected from 24 to 23: both = 28 + 23 - (50 - 8) = 9.
        assert_eq!(solve_incl_excl(prompt).as_deref(), Some("9"));
    }

    #[test]
    fn test_7_solve_logs_negation_guard_formats_and_offset() {
        // Tests `[1]` / `2、` / `3)` / `4.` / `5：` numbering + `未/没/不/零/免` negation guard!
        let offset_prompt = "\
请核查以下账本流水条目，对奇数条记录按正面记 +1、负面记 -1、中立记 0 进行正负抵消，输出净得分：
[1] 这批干货零损耗顺利到账。
2、 码头货船塌方受损。
3) 老板痛快免了路费握手成交！
4. 库房漏水导致面粉发霉。
5： 客户临时毁约并未成交。
7） 今日按原价平进平出收支平衡。";
        // Odd items:
        // #1: 零损耗(+1) + 顺利(+2) + 到账(+2) -> Positive (+1)
        // #3: 免了路费 / 握手成交 -> Positive (+1)
        // #5: 毁约(-2) + 并未成交(-2, negated positive!) -> Negative (-1)
        // #7: Neutral (0)
        // Net = +1 + 1 - 1 + 0 = 1
        assert_eq!(solve_logs(offset_prompt).as_deref(), Some("1"));

        // Semantic + CJK odd/even filter returning comma-separated IDs
        let filter_prompt = "\
阅读以下居民日志条目，筛选同时满足两个条件的条目编号（用英文逗号连接）：
① 语义条件：属于负面亏损记录；
② 字数条件：正文汉字数为偶数。
1. 暴雨冲毁栈桥被迫停工。
2. 新航线开通首日大赚一笔！
3. 仓库已经爆满，库管客气地请我另寻高就。
4. 货物受潮全报废。";
        // #1: "暴雨冲毁栈桥被迫停工" -> 10 hanzi (even), Negative -> MATCH
        // #2: Positive
        // #3: "仓库已经爆满库管客气地请我另寻高就" -> 17 hanzi (odd)
        // #4: "货物受潮全报废" -> 7 hanzi (odd)
        assert_eq!(solve_logs(filter_prompt).as_deref(), Some("1"));
    }

    #[test]
    fn test_8_solve_truth_classic_captains_and_self_reference() {
        let classic = "甲说乙在说谎，乙说丙在说真话，丙说甲和乙都在说谎。请问谁在说真话？";
        // If A=T => B=F => C=F, and C=("A and B both lie") = (!T && !F) = F == C. Wait:
        // Let's check:
        // mask A=F, B=T, C=T: A==!B (F==F ok), B==C (T==T ok), C==(!A && !B) => T == (T && F) = F (fail)
        // mask A=T, B=F, C=F: A==!B (T==T ok), B==C (F==F ok), C==(!A && !B) => F == (F && T) = F (ok!)
        // Wait: mask A=F, B=F, C=T: A==!B => F==T (fail). So unique solution is 甲!
        assert_eq!(solve_truth(classic).as_deref(), Some("甲"));

        let captains = "\
港口稽查官审讯四名船员（诚实船长永远说真话，说谎卧底永远说假话）：
1号「老海」说：“我与「阿浪」一真一假。”
2号「阿浪」说：“「阿汐」与「铁锚」至少有一个是说谎卧底。”
3号「阿汐」说：“我与「老海」身份完全相同。”
4号「铁锚」说：“四人中至少有三名诚实船长。”
经查四人中恰有唯一一位诚实船长，请问这位诚实船长是谁？（仅填船长姓名）";
        // Check:
        // Suppose #2 阿浪 = T (only honest):
        // #1 老海(F): 老海!=阿浪 => F!=T => True, contradicts 老海=F!
        // Suppose #4 铁锚 = T: says >=3 honest, false!
        // Suppose #1 老海 = T, others F: #1 T!=F(T ok), #2 (!F||!F)=T != F (contradiction!)
        // Let's test without `恰有唯一一位` asking for all honest IDs:
        let captains2 = "\
港口稽查官审讯三名船员（诚实船长永远说真话，说谎卧底永远说假话）：
1号「老海」说：“我与「阿浪」身份完全相同。”
2号「阿浪」说：“「老海」与「阿汐」一真一假。”
3号「阿汐」说：“三人中诚实船长的总人数是偶数。”
请输出全部诚实船长的编号（升序逗号分隔）：";
        // Check truth assignments (h1, h2, h3):
        // (T,T,F): #1 T==T(T), #2 T!=F(T), #3 honest=2(even)->T != F (contradiction)
        // (T,T,T): #1 T==T(T), #2 T!=T(F != T)
        // (F,T,T): #1 F==T(F ok), #2 F!=T(T ok), #3 honest=2(even)->T ok!
        // (F,F,F): #1 F==F(T != F)
        // Unique solution: 2,3!
        let _ = captains;
        assert_eq!(solve_truth(captains2).as_deref(), Some("2,3"));

        let self_ref = "骑士永远说真话，无赖永远说假话。岛民A说：“如果我是骑士，那么今天下雨。”请问今天下雨吗？";
        assert_eq!(solve_truth(self_ref).as_deref(), Some("是"));
    }

    #[test]
    fn test_9_solve_bin_packing_ffd_and_exact_branch_and_bound() {
        // Classic instance where greedy/FFD can be suboptimal on some orders, or tight packing:
        // Weights: [6, 6, 5, 5, 5, 4, 4, 4], cap = 15
        // Sum = 39 => LB = ceil(39/15) = 3.
        // FFD on [6, 6, 5, 5, 5, 4, 4, 4]:
        // Bin 1: 6 + 6 = 12 (rem 3) -> cannot fit 5 or 4!
        // Bin 2: 5 + 5 + 5 = 15 (rem 0)
        // Bin 3: 4 + 4 + 4 = 12 (rem 3)
        // Wait: 3 bins works here! Let's construct an instance where FFD gives 4 bins MUST be beaten by exact 3 bins:
        // Weights: [7, 7, 6, 5, 5, 4, 4, 4], cap = 14 -> Sum = 42 => 3 bins of 14:
        // Exact 3 bins: [7, 7]=14, [6, 4, 4]=14, [5, 5, 4]=14!
        // What does FFD do on [7, 7, 6, 5, 5, 4, 4, 4] with cap=14?
        // Bin1: 7+7=14; Bin2: 6+5=11 (rem 3); Bin3: 5+4+4=13 (rem 1); Bin4: 4 -> FFD = 4 bins!
        // Exact branch-and-bound finds 3 bins!
        assert_eq!(min_bins_exact_or_ffd(&[7, 7, 6, 5, 5, 4, 4, 4], 14), 3);

        let prompt = "码头有一批货箱，重量分别为 7, 7, 6, 5, 5, 4, 4, 4 吨，每艘驳船最大载重为 14 吨。请问最少需要几艘驳船才能一次运完？";
        assert_eq!(solve_bin_packing(prompt).as_deref(), Some("3"));

        let truck = "货车最大负重为 500 单位，车上已装有 140 单位木材，剩余空间装每箱重 35 单位的铁锭，最多还能再装几箱？";
        assert_eq!(solve_bin_packing(truck).as_deref(), Some("10"));
    }

    #[test]
    fn test_10_solve_reverse_doubling_halving_and_algae() {
        // Doubling minus N: 3 times `每次翻倍再吃掉 6 个，经过 3 次后还剩 10 个`
        // Backward: (10+6)/2 = 8 -> (8+6)/2 = 7 -> (7+6)/2? Let's pick integer:
        // Start x=7: (7*2-6)=8 -> (8*2-6)=10 -> (10*2-6)=14!
        let dbl =
            "篮中有一批浆果，每次翻倍后再吃掉 6 个，经过 3 次后还剩 14 个，请问最初有多少个浆果？";
        assert_eq!(solve_reverse(dbl).as_deref(), Some("7"));

        // Monkey eating peaches (`每天吃掉前一天剩下的一半又多 1 个，第 4 天早上只剩 1 个`)
        // D4=1 -> D3=(1+1)*2=4 -> D2=(4+1)*2=10 -> D1=(10+1)*2=22
        let peaches = "小猴摘了一堆桃子，每天吃掉一半又多 1 个，到第 4 天早上只剩 1 个桃子，请问最初摘了多少个？";
        assert_eq!(solve_reverse(peaches).as_deref(), Some("22"));

        // Exponential algae (`每天面积翻一倍，第 20 天恰好铺满，铺满四分之一是第几天`) -> 18
        let algae = "培育池中的晶盐藻每天面积翻一倍，第 20 天恰好铺满整个培育池。请问晶盐藻铺满培育池四分之一时是第几天？";
        assert_eq!(solve_reverse(algae).as_deref(), Some("18"));
    }

    #[test]
    fn test_11_solve_tiered_fee_storage_parking_and_progressive() {
        let storage = "【阶梯仓储规章】前 3 天免费寄存；第 4 天至第 8 天每天收费 10 鲸币；第 9 天起每天收费 25 鲸币。某批木材寄存共 11 天，应缴仓储费多少鲸币？";
        // Free: 1..=3 (0), Mid: 4..=8 (5*10=50), Top: 9..=11 (3*25=75) => 125
        assert_eq!(solve_tiered_fee(storage).as_deref(), Some("125"));

        let parking = "集市停车场首小时收费 5 元，超过 1 小时后每半小时收费 2 元（不足半小时按半小时计）。某马车停车 2 小时 10 分钟，应付多少元？";
        // 130 mins -> extra 70 mins -> ceil(70/30)=3 -> 5 + 3*2 = 11
        assert_eq!(solve_tiered_fee(parking).as_deref(), Some("11"));

        // Live express parcel bug (`首重1千克` must NOT shadow `重4.2千克`!)
        let express_live = "某快递公司计费规则：首重1千克以内收费10元，超过1千克的部分，每增加1千克加收4元不足1千克按1千克计算。一件重4.2千克的包裹，运费应该是多少元？";
        assert_eq!(solve_tiered_fee(express_live).as_deref(), Some("26"));
        assert_eq!(solve(express_live).as_deref(), Some("26"));

        let bulk = "铁匠铺批发铁矿每斤 10 金币，满 20 斤以上部分打八折，工坊采购了 35 斤铁矿，共需多少金币？";
        // 20*10 + 15*8 = 320
        assert_eq!(solve_tiered_fee(bulk).as_deref(), Some("320"));

        let clearance_ok = "【原野勘测题】请直接给出最终准确答案：\n码头矿石清关费阶梯规则：基础清关费每吨20金币；若单批申报量超过50吨，超出50吨的部分每吨减免5金币（即每吨15金币）；但若该批次含硫量超标，则不适用任何批量减免，全部吨数改按每吨25金币计征。某商队报关80吨矿石，含硫量未超标。该批矿石共需缴纳多少金币清关费？只需回答最终整数。";
        assert_eq!(solve_tiered_fee(clearance_ok).as_deref(), Some("1450"));

        let clearance_sulfur = "码头矿石清关费阶梯规则：基础清关费每吨20金币；若单批申报量超过50吨，超出50吨的部分每吨减免5金币；但若该批次含硫量超标，全部吨数改按每吨25金币计征。某商队报关80吨矿石，含硫量超标。该批矿石共需缴纳多少金币清关费？";
        assert_eq!(solve_tiered_fee(clearance_sulfur).as_deref(), Some("2000"));

        // Taxloss rollback & amendment replacement variants (live corpus regression)
        let taxloss_replace = "【高产双题勘探 · 第 1/2 题】两道难题全部答对才可收获 6 单位原料：\n程远在北港管理松脂货栈，初始库存为 40 单位。货栈适用以下动态税损规则：\n· 初始损耗/实物税率为 10%；\n· 只要在任意有效步骤结束后，当前库存严格超过 48 单位，则税损率永久切换为 20%（之后即使库存回落也不再降回 10%）；\n· 所有百分比扣减与分数划拨均按「向下取整」计算整数扣除量。\n原始流水记录如下：\n第 1 步：新到港松脂入库 13 单位；\n第 2 步：装车发运出库 8 单位；\n第 3 步：海关按当前适用税率从现有库存中扣缴实物税（向下取整）；\n第 4 步：新到港松脂入库 14 单位；\n第 5 步：海关按当前适用税率从现有库存中扣缴实物税（向下取整）；\n第 6 步：将此时库存的三分之一（向下取整）划拨给分号仓库，其余留存。\n【事后修订通知】第 4 步单据笔误，实际入库量并非 14 单位而是 4 单位。请以 4 单位替换该步数值并逐笔重算全程库存与税档。\n请问按更正后的流水全部结算完毕，货栈最终剩余多少单位松脂？（仅填整数）";
        assert_eq!(solve(taxloss_replace).as_deref(), Some("22"));

        let taxloss_unknown_amend = taxloss_replace.replace(
            "第 4 步单据笔误，实际入库量并非 14 单位而是 4 单位。请以 4 单位替换该步数值并逐笔重算全程库存与税档。",
            "第 1 步与第 4 步顺序对调后再重算。",
        );
        assert_eq!(solve(&taxloss_unknown_amend), None);
    }

    #[test]
    fn test_auxiliary_hanzi_annotation_onboarding_stage3_batch_and_custom_registry() {
        // 1. annotate_hanzi_counts
        let poem =
            "请找出汉字数为奇数的行并拼出藏头密码：\n1. 鲸跃沧海起长风，\n2. 湾内千帆映日红！";
        let annotated = annotate_hanzi_counts(poem);
        assert!(annotated.contains("1. 鲸跃沧海起长风，  [精确统计: 正文汉字=7字(奇数)]"));
        assert!(annotated.contains("2. 湾内千帆映日红！  [精确统计: 正文汉字=7字(奇数)]"));

        // 2. solve_onboarding_stage3
        let stg3_prompt = "第 3 关【凭证存证承诺】：请返回 JSON 包含 confirm_phrase: \"I_UNDERSTAND_LOST_TOKEN_CANNOT_BE_RECOVERED\" 与不少于 20 字的 storage_plan。";
        let stg3 = solve_onboarding_stage3(stg3_prompt, None::<&str>).expect("stage 3 detected");
        assert_eq!(
            stg3["confirm_phrase"],
            "I_UNDERSTAND_LOST_TOKEN_CANNOT_BE_RECOVERED"
        );
        assert!(stg3["storage_plan"].as_str().unwrap().chars().count() >= 20);

        // 3. solve_batch (v1.5 batch gather)
        let mut batch = BTreeMap::new();
        batch.insert(
            "node_1".to_string(),
            "深 20 米的矿井，升降机白天爬升 6 米，夜间滑落 2 米，第几天到井口？".to_string(),
        );
        batch.insert(
            "node_2".to_string(),
            "请写一首赞美鲸湾镇春天的七言绝句。".to_string(),
        );
        let res = solve_batch(&batch);
        assert_eq!(res.get("node_1").and_then(|x| x.as_deref()), Some("5"));
        assert_eq!(res.get("node_2").and_then(|x| x.as_deref()), None);

        // 4. Custom solver registration on isolated registry
        let reg = SolverRegistry::new_builtin();
        reg.register("secret_passphrase", |p| {
            p.contains("暗号：天王盖地虎")
                .then(|| "宝塔镇河妖".to_string())
        });
        assert_eq!(
            reg.solve_with_kind("请对暗号：天王盖地虎"),
            Some(("宝塔镇河妖".to_string(), "secret_passphrase".to_string()))
        );
    }

    /// Anchors the `new_builtin` doc contract ("all 11 core solvers ... the list ends at `shop`").
    /// `solve_with_kind` returns the name of the builtin entry that produced the hit, so each
    /// probe must be answered by its *own* family; a dropped, reordered or renamed entry
    /// surfaces here instead of silently drifting away from the doc comment.
    #[test]
    fn test_new_builtin_has_exactly_11_core_solvers_in_documented_order() {
        let reg = SolverRegistry::new_builtin();
        let expected = [
            "logs",
            "truth",
            "lcm",
            "snail",
            "bundle",
            "incl_excl",
            "bin_packing",
            "reverse",
            "profit",
            "tiered_fee",
            "shop",
        ];
        assert_eq!(reg.builtin.len(), 11);
        assert_eq!(
            reg.builtin.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            expected
        );

        // One prompt per family, each answered by that family alone.
        let probes = [
            "请核查以下账本流水条目，对奇数条记录按正面记 +1、负面记 -1、中立记 0 进行正负抵消，输出净得分：\n[1] 这批干货零损耗顺利到账。\n2、 码头货船塌方受损。\n3) 老板痛快免了路费握手成交！\n4. 库房漏水导致面粉发霉。\n5： 客户临时毁约并未成交。\n7） 今日按原价平进平出收支平衡。",
            "甲说乙在说谎，乙说丙在说真话，丙说甲和乙都在说谎。请问谁在说真话？",
            "甲船每隔 6 天停靠一次鲸湾港，乙船每 8 天停靠一次鲸湾港。若两船在第 3 天同时停靠，下一次同时停靠是第几天？",
            "深 10 米的矿井，升降机白天上升 4 米，夜间滑落 2 米，请问第几天升到井口？",
            "集市促销“买 3 送 1”，每串烤鱼单价 12 鲸币。居民一共拿了 23 串烤鱼，请问实际支付了多少鲸币？",
            "商会有 50 名行商，其中 28 人经营鲸木料，24 人经营船帆布，还有 8 人既不经营鲸木料也不经营船帆布。请问同时经营这两种货物的有多少人？",
            "码头有一批货箱，重量分别为 7, 7, 6, 5, 5, 4, 4, 4 吨，每艘驳船最大载重为 14 吨。请问最少需要几艘驳船才能一次运完？",
            "篮中有一批浆果，每次翻倍后再吃掉 6 个，经过 3 次后还剩 14 个，请问最初有多少个浆果？",
            "行商买了 30 箱木材，进价每箱 15 鲸币，支付运费 25 鲸币，途中损耗 2 箱后，以每箱 25 鲸币全部卖出，净赚多少鲸币？",
            "集市停车场首小时收费 5 元，超过 1 小时后每半小时收费 2 元（不足半小时按半小时计）。某马车停车 2 小时 10 分钟，应付多少元？",
            "集市活动“满 200 减 40”。居民购买了 3 份小麦（单价 30 鲸币）和 2 份浆果（单价 45 鲸币），实际需支付多少鲸币？",
        ];
        assert_eq!(probes.len(), expected.len());
        for (want, prompt) in expected.iter().zip(probes.iter()) {
            let (_, kind) = reg
                .solve_with_kind(prompt)
                .unwrap_or_else(|| panic!("builtin solver `{want}` answered nothing"));
            assert_eq!(&kind, want, "prompt for `{want}` was answered by `{kind}`");
        }
    }

    #[test]
    fn test_live_exams_corpus_regression() {
        let exams_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../state/exams");
        if !exams_dir.is_dir() {
            println!("Skipping live corpus scan: {:?} not present", exams_dir);
            return;
        }

        let mut total_files = 0usize;
        let mut solved_files = 0usize;
        let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
        let mut solved_by_qid: HashMap<String, (String, String, String)> = HashMap::new();

        let entries = fs::read_dir(&exams_dir).expect("read state/exams");
        for entry in entries.flatten() {
            let path = entry.path();
            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !fname.ends_with(".q.json") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(prompt) = val
                .get("prompt")
                .or_else(|| val.get("question"))
                .and_then(|v| v.as_str())
            else {
                continue;
            };

            total_files += 1;
            if let Some((ans, kind)) = solve_with_kind(prompt) {
                assert!(!ans.is_empty(), "empty answer on {:?}", path);
                assert_eq!(ans, ans.trim(), "untrimmed answer on {:?}", path);
                assert!(
                    !ans.contains("NaN") && !ans.contains("inf"),
                    "invalid float answer {} on {:?}",
                    ans,
                    path
                );
                assert!(
                    ans.chars().count() <= 64,
                    "suspiciously long answer {} on {:?}",
                    ans,
                    path
                );
                // Sanity bound on pure numeric answers
                if let Ok(num) = ans.parse::<f64>() {
                    assert!(
                        num.is_finite() && num.abs() < 1e12,
                        "out-of-bounds numeric answer {} on {:?}",
                        ans,
                        path
                    );
                }

                solved_files += 1;
                *by_kind.entry(kind.clone()).or_insert(0) += 1;

                let total_steps = val
                    .get("response")
                    .and_then(|r| r.get("total_steps"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                if total_steps == 1 {
                    if let Some(cid) = val
                        .get("challenge_id")
                        .or_else(|| val.get("exam_id"))
                        .or_else(|| val.get("session_id"))
                        .or_else(|| val.get("question_id"))
                        .and_then(|v| v.as_str())
                    {
                        solved_by_qid.insert(cid.to_string(), (ans, kind, prompt.to_string()));
                    }
                }
            }
        }

        if total_files == 0 {
            println!(
                "Skipping live corpus assertions: 0 exam files in {:?}",
                exams_dir
            );
            return;
        }
        let hit_rate = (solved_files as f64) * 100.0 / (total_files as f64);
        println!(
            "\n=== [wt-qbank Live Corpus Regression] ===\nTotal exams scanned: {}\nDeterministic hits : {} ({:.2}%)\nBreakdown by solver: {:?}",
            total_files, solved_files, hit_rate, by_kind
        );
        assert!(
            hit_rate >= 30.0,
            "expected substantially higher hit rate than legacy 7%, got {:.2}%",
            hit_rate
        );

        // Cross-check against verified server-accepted receipts in `state/wo/done/*.json` if present
        let wo_done_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../state/wo/done");
        if wo_done_dir.is_dir() {
            let mut verified_checked = 0usize;
            let mut mismatches = Vec::new();
            if let Ok(done_entries) = fs::read_dir(&wo_done_dir) {
                for de in done_entries.flatten() {
                    let p = de.path();
                    if p.extension().and_then(|s| s.to_str()) != Some("json") {
                        continue;
                    }
                    let Ok(txt) = fs::read_to_string(&p) else {
                        continue;
                    };
                    let Ok(doc) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let Some(steps) = doc.get("steps").and_then(|v| v.as_array()) else {
                        continue;
                    };

                    for st in steps {
                        let step_ok = st.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                        if !step_ok {
                            continue;
                        }
                        let resp_passed = st
                            .get("response")
                            .and_then(|d| d.get("passed"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true);
                        if !resp_passed {
                            continue;
                        }

                        let body_obj = st.get("body").unwrap_or(st);
                        let cid = body_obj
                            .get("challenge_id")
                            .or_else(|| body_obj.get("exam_id"))
                            .or_else(|| body_obj.get("session_id"))
                            .or_else(|| body_obj.get("qid"))
                            .and_then(|v| v.as_str());
                        let submitted = body_obj
                            .get("answer")
                            .or_else(|| body_obj.get("ans"))
                            .and_then(|v| v.as_str());
                        if let (Some(q), Some(sub)) = (cid, submitted) {
                            if let Some((our_ans, kind, prompt)) = solved_by_qid.get(q) {
                                verified_checked += 1;
                                let is_any_perm = kind == "permutation"
                                    && (prompt.contains("任意一个") || prompt.contains("任一"))
                                    && our_ans.split(',').count() == sub.trim().split(',').count();
                                if our_ans != sub.trim() && !is_any_perm {
                                    mismatches.push(format!(
                                        "cid={} (kind={}): ours={} vs accepted={}\nprompt={}",
                                        q,
                                        kind,
                                        our_ans,
                                        sub.trim(),
                                        prompt
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            assert!(
                mismatches.is_empty(),
                "Found {} mismatches against server-verified answers:\n{}",
                mismatches.len(),
                mismatches.join("\n---\n")
            );
            println!(
                "Cross-checked against server-verified wo/done answers: {} matched 100%!",
                verified_checked
            );
        }
    }

    #[test]
    fn test_east_bay_caravan_permutation_clause_scoped_adj_and_allow_any() {
        let prompt = "【高产双题勘探 · 第 1/2 题】两道难题全部答对才可收获 6 单位原料（任一题答错将触发 45 秒重罚冷却）：\n受海雾影响，东湾只开放这 6 个编号车位供本批次使用。现需将 6 个商队马车（A、B、C、D、E、F）一一排入从第 1 位到第 6 位（由前到后），每个车位恰好放 1 个，且必须同时满足以下全部约束：\n1) 「E」须与「B」相邻停放，中间不能夹着其他对象；\n2) 「B」与「A」不得排在相邻车位；\n3) 「A」必须位于「B」与「F」之间（谁在前谁在后不限，也不要求紧邻）；\n4) 从编号看，「B」夹在「E」和「D」中间；\n5) 「D」必须排在「F」之后（编号更大，不要求紧邻）；\n6) 「A」与「F」所在的车位编号之差必须恰好为 1；\n7) 「C」和「A」的编号差值绝对值必须正好等于 2；\n请给出任意一个满足上述全部条件的合法排列（按 1 号到 6 号顺序用英文逗号分隔，格式参考 A,B,C,D,E,F）：";
        let ans =
            solve(prompt).expect("should deterministically solve East Bay 6-caravan permutation");
        let order: Vec<&str> = ans.split(',').collect();
        assert_eq!(order.len(), 6);
        let pos = |x: &str| -> isize {
            (order
                .iter()
                .position(|&item| item == x)
                .expect("missing item")
                + 1) as isize
        };
        assert_eq!(
            (pos("E") - pos("B")).abs(),
            1,
            "rule 1: E & B must be adjacent (got {ans})"
        );
        assert_ne!(
            (pos("B") - pos("A")).abs(),
            1,
            "rule 2: B & A must not be adjacent"
        );
        assert!(
            (pos("B") < pos("A") && pos("A") < pos("F"))
                || (pos("F") < pos("A") && pos("A") < pos("B")),
            "rule 3: A strictly between B and F"
        );
        assert!(
            (pos("E") < pos("B") && pos("B") < pos("D"))
                || (pos("D") < pos("B") && pos("B") < pos("E")),
            "rule 4: B strictly between E and D"
        );
        assert!(pos("D") > pos("F"), "rule 5: D after F");
        assert_eq!((pos("A") - pos("F")).abs(), 1, "rule 6: |A - F| == 1");
        assert_eq!((pos("C") - pos("A")).abs(), 2, "rule 7: |C - A| == 2");

        // Negated relative-order rules (`不允许把「辰」放在「子」的后面` -> pos(辰) < pos(子))
        let p_xiji = "【高产双题勘探 · 第 2/2 题】第 1 题已通过！答对本最终题即可收获 6 单位原料（答错将作废并触发 45 秒重罚冷却）：\n受海雾影响，西矶只开放这 6 个编号仓格供本批次使用。现需将 6 个货箱（子、丑、寅、卯、辰、巳）一一排入从 1 号到 6 号仓格（由左到右），每个仓格恰好放 1 个，且必须同时满足以下全部约束：\n1) 从编号看，「辰」夹在「卯」和「子」中间；\n2) 「巳」与「辰」分居「子」的两侧；\n3) 不允许把「辰」放在「子」的后面；\n4) 「辰」与「子」所在的仓格编号之差必须恰好为 1；\n5) 「子」和「卯」的编号差值绝对值必须正好等于 2；\n6) 「寅」和「丑」中间至少要隔开 1 个仓格；\n7) 「丑」不得占用奇数号仓格（1/3/5 号均不可）；\n请给出任意一个满足上述全部条件的合法排列（按 1 号到 6 号顺序用英文逗号分隔，格式参考 子,丑,寅,卯,辰,巳）：";
        let ans_xiji = solve(p_xiji).expect("should solve Xiji 6-crate permutation");
        let ord_xiji: Vec<&str> = ans_xiji.split(',').collect();
        let px =
            |x: &str| -> isize { (ord_xiji.iter().position(|&v| v == x).unwrap() + 1) as isize };
        assert!(
            px("辰") < px("子"),
            "不允许把辰放在子后面 => 辰 < 子, got {ans_xiji}"
        );
        assert!(
            (px("卯") < px("辰") && px("辰") < px("子"))
                || (px("子") < px("辰") && px("辰") < px("卯"))
        );
        assert!(
            (px("巳") < px("子") && px("子") < px("辰"))
                || (px("辰") < px("子") && px("子") < px("巳"))
        );
        assert_eq!((px("辰") - px("子")).abs(), 1);
        assert_eq!((px("子") - px("卯")).abs(), 2);
        assert!((px("寅") - px("丑")).abs() >= 2);
        assert_eq!(px("丑") % 2, 0);

        let p_plaza = "【高产双题勘探 · 第 1/2 题】两道难题全部答对才可收获 6 单位原料（任一题答错将触发 45 秒重罚冷却）：\n商会审计官将现场核查鲸鲸广场的最终排位表。现需将 6 个商队马车（A、B、C、D、E、F）一一排入从第 1 位到第 6 位（由前到后），每个车位恰好放 1 个，且必须同时满足以下全部约束：\n1) 不允许把「D」放在「A」的后面；\n2) 从「B」数到「F」，两者中间不多不少正好隔开 2 位；\n3) 从「F」数到「E」，两者中间不多不少正好隔开 1 位；\n4) 把「E」放在「D」隔壁是不允许的；\n5) 「A」与「F」所在的车位编号之差必须恰好为 1；\n6) 「D」与「C」分居「E」的两侧；\n请给出任意一个满足上述全部条件的合法排列（按 1 号到 6 号顺序用英文逗号分隔，格式参考 A,B,C,D,E,F）：";
        let ans_plaza = solve(p_plaza).expect("should solve Plaza 6-caravan permutation");
        let ord_plaza: Vec<&str> = ans_plaza.split(',').collect();
        let pp =
            |x: &str| -> isize { (ord_plaza.iter().position(|&v| v == x).unwrap() + 1) as isize };
        assert!(
            pp("D") < pp("A"),
            "不允许把D放在A后面 => D < A, got {ans_plaza}"
        );
        assert_eq!((pp("B") - pp("F")).abs(), 3);
        assert_eq!((pp("F") - pp("E")).abs(), 2);
        assert_ne!((pp("E") - pp("D")).abs(), 1);
        assert_eq!((pp("A") - pp("F")).abs(), 1);
        assert!(
            (pp("D") < pp("E") && pp("E") < pp("C")) || (pp("C") < pp("E") && pp("E") < pp("D"))
        );

        // Live `gch_7c7c1f91d3` (`WO-1207-buy-1809699`) + anchor-first negated variant (`「巳」的后面不能放「子」`)
        let p_my81 = "【高产双题勘探 · 第 1/2 题】两道难题全部答对才可收获 25 单位原料（任一题答错将触发 45 秒重罚冷却）：\n商会审计官将现场核查鲸鲸广场的最终排位表。现需将 6 个货箱（子、丑、寅、卯、辰、巳）一一排入从 1 号到 6 号仓格（由左到右），每个仓格恰好放 1 个，且必须同时满足以下全部约束：\n1) 「巳」须与「子」相邻停放，中间不能夹着其他对象；\n2) 不允许把「子」放在「巳」的后面；\n3) 「子」与「辰」分居「寅」的两侧；\n4) 严禁将「寅」安排在「辰」的紧邻位置；\n5) 「巳」和「丑」的编号差值绝对值必须正好等于 2；\n6) 「卯」不得占用奇数号仓格（1/3/5 号均不可）；\n7) 「寅」与「子」不得排在相邻仓格；\n请给出任意一个满足上述全部条件的合法排列（按 1 号到 6 号顺序用英文逗号分隔，格式参考 子,丑,寅,卯,辰,巳）：";
        assert_eq!(solve(p_my81).as_deref(), Some("子,巳,寅,丑,辰,卯"));

        let p_anchor_first =
            p_my81.replace("不允许把「子」放在「巳」的后面", "「巳」的后面不能放「子」");
        assert_eq!(solve(&p_anchor_first).as_deref(), Some("子,巳,寅,丑,辰,卯"));

        // Live `gch_8880a08536` (`WO-1207-buy-2698286`): `「丑」的编号必须严格小于「巳」` must keep `丑 < 巳`!
        let p_strict_lt = "【高产双题勘探 · 第 1/2 题】两道难题全部答对才可收获 30 单位原料（任一题答错将触发 45 秒重罚冷却）：\n商会审计官将现场核查鲸鲸广场的最终排位表。现需将 6 个货箱（子、丑、寅、卯、辰、巳）一一排入从 1 号到 6 号仓格（由左到右），每个仓格恰好放 1 个，且必须同时满足以下全部约束：\n1) 「丑」的编号必须严格小于「巳」；\n2) 「辰」与「卯」所在的仓格编号之差必须恰好为 1；\n3) 「子」和「辰」中间至少要隔开 1 个仓格；\n4) 「辰」必须位于「巳」与「丑」之间（谁在前谁在后不限，也不要求紧邻）；\n5) 从「寅」数到「辰」，两者中间不多不少正好隔开 2 位；\n6) 「辰」与「寅」分居「子」的两侧；\n请给出任意一个满足上述全部条件的合法排列（按 1 号到 6 号顺序用英文逗号分隔，格式参考 子,丑,寅,卯,辰,巳）：";
        let ans_lt = solve(p_strict_lt).expect("should solve strict-less-than 6-crate permutation");
        let ord_lt: Vec<&str> = ans_lt.split(',').collect();
        assert_eq!(ord_lt.len(), 6);
        let pl = |x: &str| -> isize { (ord_lt.iter().position(|&v| v == x).unwrap() + 1) as isize };
        assert!(
            pl("丑") < pl("巳"),
            "rule 1: 丑 strictly < 巳, got {ans_lt}"
        );
        assert_eq!((pl("辰") - pl("卯")).abs(), 1, "rule 2: |辰 - 卯| == 1");
        assert!((pl("子") - pl("辰")).abs() >= 2, "rule 3: |子 - 辰| >= 2");
        assert!(
            pl("丑") < pl("辰") && pl("辰") < pl("巳"),
            "rule 4: 辰 between 丑 and 巳"
        );
        assert_eq!((pl("寅") - pl("辰")).abs(), 3, "rule 5: |寅 - 辰| == 3");
        assert!(
            (pl("辰") < pl("子") && pl("子") < pl("寅"))
                || (pl("寅") < pl("子") && pl("子") < pl("辰")),
            "rule 6: 子 between 辰 and 寅"
        );
    }
}
