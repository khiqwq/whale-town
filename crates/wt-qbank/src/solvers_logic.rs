//! Deterministic log-polarity, truth-table logic, bin-packing/knapsack, and structural solvers:
//! `solve_logs`, `solve_truth`, `solve_bin_packing`, plus permutation, warehouse rollback,
//! shipping Dijkstra, and pure-Rust Python loop/arithmetic snippet evaluation.

use crate::header::{count_hanzi, parse_cn_or_int, strip_exam_header, strip_header_only};
use regex::Regex;
use std::collections::{BinaryHeap, HashMap, HashSet};

// ============================================================================
// 7. solve_logs: Resident Ledger / Log Filtering & Positive-Negative Offset
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogPolarity {
    Positive,
    Negative,
    Neutral,
    Unknown,
}

/// High-priority unambiguous idioms/clauses where superficial positive/negative words are overridden
/// (e.g. `"原以为稳赚，结账反倒倒贴"` or `"辛苦赚的利润全赔光"` or `"仓库已经爆满...另寻高就"`).
const STRONG_NEG_PHRASES: &[&str] = &[
    "另寻高就",
    "谈崩",
    "不欢而散",
    "全赔光",
    "倒贴",
    "倒亏",
    "净亏",
    "血本无归",
    "打水漂",
    "分文不收",
    "一文钱都不肯出",
    "不肯出",
    "没收回",
    "一单也没开张",
    "没开张",
    "没发芽",
    "不合格",
    "无人问津",
    "动弹不得",
    "颗粒无收",
    "免谈",
    "退票",
    "撤单走人",
    "亏本撤回",
    "独自埋单",
    "临阵溜号",
    "反悔撤资",
    "被迫停工",
    "被迫撤离",
    "反悔告吹",
    "空手而归",
    "赔掉",
    "赔进去",
    "白跑一趟",
    "白忙一场",
    "白搭了",
    "白晒了",
    "上了大当",
    "沉入海底",
    "低价贱卖",
    "全废了",
    "全报废",
    "散架报废",
    "关门送客",
    "把柜门关上",
    "原路折返",
    "原封不动拉回",
    "过期作废",
    "全额退款",
    "拒收退货",
    "遭客户拒收",
    "资格直接被取消",
    "取消了全部订单",
    "吃不消只好作罢",
    "趴窝",
];

const STRONG_POS_PHRASES: &[&str] = &[
    "财富自由",
    "加价四成全部收走",
    "全部收走",
    "免了路费",
    "免租",
    "免费授权",
    "免费模具",
    "减免停泊费",
    "齐声叫好",
    "一分不少",
    "合不拢嘴",
    "不用绕",
    "不用再贴钱",
    "落袋为安",
    "盆满钵满",
    "日进斗金",
    "水涨船高",
    "拔得头筹",
    "抢购一空",
    "一口包圆",
    "全包圆",
    "握手成交",
    "当场结清",
    "稳稳入账",
    "稳健进账",
    "回本速度非常惊人",
    "赚回两倍本金",
    "把路费全赚回",
    "满载宝藏归来",
    "丰厚红利",
    "双倍赏金",
    "批发特惠",
    "成本直降",
    "路费直降",
    "通行费瞬间减半",
    "收益全稳",
    "销路彻底稳",
    "远超预期",
    "创了新高",
    "追加订货",
    "口碑炸裂",
];

const NEUTRAL_PHRASES: &[&str] = &[
    "不赚不亏",
    "收支平衡",
    "盈亏持平",
    "零盈利零亏损",
    "无盈无亏",
    "账面持平",
    "例行盘点无异常",
    "正常轮休",
    "按原价平进平出",
];

const POS_WORDS: &[&str] = &[
    "净赚",
    "净收",
    "大赚",
    "多赚",
    "盈利",
    "获利",
    "丰收",
    "满产",
    "摘满",
    "溢价",
    "畅销",
    "大卖",
    "红火",
    "清光",
    "秒走",
    "秒拍",
    "签约",
    "签下长约",
    "达成联营",
    "达成",
    "成交",
    "敲定",
    "回款",
    "结清",
    "到账",
    "入账",
    "售罄",
    "分红",
    "返利",
    "补贴",
    "减免",
    "免税",
    "省下",
    "省去",
    "降费",
    "暴涨",
    "大涨",
    "看涨",
    "蹭蹭涨",
    "翻了一倍",
    "翻了好几番",
    "载重翻倍",
    "速度翻倍",
    "顺利交付",
    "顺利完成",
    "顺利",
    "痛快收下",
    "痛快拍板",
    "周转顺畅",
    "高价卖",
    "高价大单",
    "高额采买",
    "好价钱",
    "赚",
];

const NEG_WORDS: &[&str] = &[
    "亏损",
    "亏本",
    "受损",
    "损失",
    "报废",
    "毁约",
    "违约",
    "解约",
    "告吹",
    "吹了",
    "撤单",
    "撤回",
    "退回",
    "退货",
    "退款",
    "拒收",
    "回绝",
    "拒绝",
    "作废",
    "作罢",
    "搁置",
    "取消",
    "罚款",
    "被罚",
    "被扣",
    "扣押",
    "塌方",
    "封航",
    "封路",
    "暗礁",
    "失火",
    "炸裂",
    "漏水",
    "淋雨",
    "受潮",
    "板结",
    "发霉",
    "霉变",
    "腐烂",
    "烂在",
    "蔫了",
    "发苦",
    "虫害",
    "减产",
    "罢工",
    "断了轴",
    "破损",
    "瑕疵",
    "暴跌",
    "骤跌",
    "腰斩",
    "滞销",
    "压价",
    "冷清",
    "摇头",
    "砸在手里",
    "砸手里",
    "赔",
    "亏",
];

const NEGATION_PREFIXES: &[&str] = &[
    "并未", "没有", "未曾", "毫无", "并非", "未", "没", "不", "零", "无",
];

fn has_negation_before(text: &str, byte_idx: usize) -> bool {
    if byte_idx == 0 {
        return false;
    }
    let prefix = &text[..byte_idx];
    // Look only within the current clause (up to 3 chars back, stopping at punctuation)
    let tail_chars: Vec<char> = prefix
        .chars()
        .rev()
        .take_while(|&c| !matches!(c, '，' | ',' | '。' | '；' | ';' | '：' | ':' | '！' | ' '))
        .take(3)
        .collect();
    let window: String = tail_chars.into_iter().rev().collect();
    // Protect positive idioms ending in `不`/`免` from false negation triggers
    if window.ends_with("一分") || window.ends_with("好不") {
        return false;
    }
    NEGATION_PREFIXES.iter().any(|neg| window.ends_with(neg))
}

fn classify_log_line(line: &str) -> LogPolarity {
    let t = line.trim();
    if NEUTRAL_PHRASES.iter().any(|p| t.contains(p)) {
        return LogPolarity::Neutral;
    }
    if STRONG_NEG_PHRASES.iter().any(|p| t.contains(p)) {
        return LogPolarity::Negative;
    }
    if STRONG_POS_PHRASES.iter().any(|p| t.contains(p)) {
        return LogPolarity::Positive;
    }

    let mut pos_score = 0i32;
    let mut neg_score = 0i32;

    for kw in POS_WORDS {
        for (idx, _) in t.match_indices(kw) {
            // Protect `"免费"` / `"免税"` vs `"未..."`
            if kw.starts_with('免') {
                pos_score += 2;
            } else if has_negation_before(t, idx) {
                // Negated positive word (e.g. `未成交`, `没赚`, `不盈利`, `零盈利`) -> negative/neutral!
                if t[..idx].ends_with('零') || t[..idx].ends_with('无') {
                    // `零盈利` alone leans neutral/negative unless paired
                    neg_score += 1;
                } else {
                    neg_score += 2;
                }
            } else {
                pos_score += 2;
            }
        }
    }

    for kw in NEG_WORDS {
        for (idx, _) in t.match_indices(kw) {
            if has_negation_before(t, idx) {
                // Negated negative word (e.g. `未受损`, `没亏损`, `零损耗`, `无破损`, `免罚款`)
                if t[..idx].ends_with('免') {
                    pos_score += 2;
                } else {
                    pos_score += 1;
                }
            } else {
                neg_score += 2;
            }
        }
    }

    if pos_score == 0 && neg_score == 0 {
        LogPolarity::Unknown
    } else if pos_score > 0 && neg_score > 0 && pos_score == neg_score {
        LogPolarity::Neutral
    } else if neg_score > pos_score {
        LogPolarity::Negative
    } else {
        LogPolarity::Positive
    }
}

pub fn solve_logs(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);
    if !(body.contains("日志")
        || body.contains("流水")
        || body.contains("账本")
        || body.contains("条目"))
    {
        return None;
    }

    // Parse numbered items supporting `1.`, `1、`, `1)`, `1）`, `1:`, `1：`, `[1]`, `(1)`, `（1）`
    let item_re = Regex::new(
        r"^\s*(?:\[\s*(\d+)\s*\]|\(\s*(\d+)\s*\)|（\s*(\d+)\s*）|(\d+)\s*[.、)）:：])\s*(.+?)\s*$",
    )
    .unwrap();

    let mut items: Vec<(u64, String)> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(c) = item_re.captures(trimmed) {
            let idx_str = c
                .get(1)
                .or_else(|| c.get(2))
                .or_else(|| c.get(3))
                .or_else(|| c.get(4))?
                .as_str();
            let idx = idx_str.parse::<u64>().ok()?;
            let text = c.get(5)?.as_str().trim().to_string();
            // Exclude rule lines like `1) ...` if they are not log sentences (log items have >=4 hanzi)
            if count_hanzi(&text) >= 4 {
                items.push((idx, text));
            }
        }
    }
    if items.len() < 2 {
        return None;
    }

    // Parse optional CJK length / parity filter (usually in `② 字数条件...` or prompt header)
    let len_scope = Regex::new(r"(?:②|字数条件)[^\n]*")
        .unwrap()
        .find(&body)
        .map_or(body.as_str(), |m| m.as_str());

    enum LenFilter {
        Any,
        Odd,
        Even,
        Ge(usize),
        Gt(usize),
        Le(usize),
        Lt(usize),
        Eq(usize),
    }

    let len_filter = if len_scope.contains("偶数") {
        LenFilter::Even
    } else if len_scope.contains("奇数") {
        LenFilter::Odd
    } else if let Some(c) = Regex::new(r"(?:大于或等于|不少于|至少)\s*(\d+)\s*个?字?")
        .unwrap()
        .captures(len_scope)
    {
        LenFilter::Ge(c.get(1)?.as_str().parse().ok()?)
    } else if let Some(c) = Regex::new(r"(?:小于或等于|不超过|至多)\s*(\d+)\s*个?字?")
        .unwrap()
        .captures(len_scope)
    {
        LenFilter::Le(c.get(1)?.as_str().parse().ok()?)
    } else if let Some(c) = Regex::new(r"(?:严格)?大于\s*(\d+)\s*个?字?")
        .unwrap()
        .captures(len_scope)
    {
        LenFilter::Gt(c.get(1)?.as_str().parse().ok()?)
    } else if let Some(c) = Regex::new(r"(?:严格)?(?:小于|少于)\s*(\d+)\s*个?字?")
        .unwrap()
        .captures(len_scope)
    {
        LenFilter::Lt(c.get(1)?.as_str().parse().ok()?)
    } else if let Some(c) = Regex::new(r"恰好为?\s*(\d+)\s*个?字?")
        .unwrap()
        .captures(len_scope)
    {
        LenFilter::Eq(c.get(1)?.as_str().parse().ok()?)
    } else {
        LenFilter::Any
    };

    let check_len = |n: usize| -> bool {
        match len_filter {
            LenFilter::Any => true,
            LenFilter::Odd => n % 2 == 1,
            LenFilter::Even => n % 2 == 0,
            LenFilter::Ge(k) => n >= k,
            LenFilter::Gt(k) => n > k,
            LenFilter::Le(k) => n <= k,
            LenFilter::Lt(k) => n < k,
            LenFilter::Eq(k) => n == k,
        }
    };

    // Mode 1: Positive-Negative Offset (`正负抵消` / `净得分` / `代数和`)
    if body.contains("抵消") || body.contains("净得分") || body.contains("代数和") {
        let mut net = 0i64;
        for &(idx, ref txt) in &items {
            // Check whether filter is on item index parity (`奇数条`/`偶数条`) vs hanzi count parity
            let ok = if body.contains("奇数条") || body.contains("奇数号") {
                (idx as usize) % 2 == 1
            } else if body.contains("偶数条") || body.contains("偶数号") {
                (idx as usize) % 2 == 0
            } else {
                check_len(count_hanzi(txt))
            };
            if !ok {
                continue;
            }
            match classify_log_line(txt) {
                LogPolarity::Positive => net += 1,
                LogPolarity::Negative => net -= 1,
                LogPolarity::Neutral => {}
                LogPolarity::Unknown => return None,
            }
        }
        return Some(net.to_string());
    }

    // Mode 2: Semantic polarity filter (`正面` vs `负面`)
    let sem_scope = Regex::new(r"(?:①|语义条件)[^\n②]*")
        .unwrap()
        .find(&body)
        .map_or(body.as_str(), |m| m.as_str());

    let want_neg =
        sem_scope.contains("负面") || (sem_scope.contains("亏损") && !sem_scope.contains("正面"));
    let want_pos =
        sem_scope.contains("正面") || (sem_scope.contains("盈利") && !sem_scope.contains("负面"));
    if !want_neg && !want_pos {
        return None;
    }
    let target_pol = if want_neg {
        LogPolarity::Negative
    } else {
        LogPolarity::Positive
    };

    let mut selected: Vec<u64> = Vec::new();
    for (idx, txt) in &items {
        let hz = count_hanzi(txt);
        if !check_len(hz) {
            continue;
        }
        let pol = classify_log_line(txt);
        if pol == LogPolarity::Unknown {
            // Refuse to guess on unknown polarity when length matches!
            return None;
        }
        if pol == target_pol {
            selected.push(*idx);
        }
    }

    // Check if asking for count (`共有几条` / `有多少条`) vs IDs (`条目编号`)
    let ask_clause = body
        .rsplit_once(['。', '\n'])
        .map_or(body.as_str(), |(_, tail)| tail);
    if (ask_clause.contains("几条") || ask_clause.contains("多少条")) && !body.contains("条目编号")
    {
        return Some(selected.len().to_string());
    }

    if selected.is_empty() {
        return None;
    }
    selected.sort_unstable();
    Some(
        selected
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(","),
    )
}

// ============================================================================
// 8. solve_truth: Exhaustive Truth-Table Logic Solver (Unique-Solution Verified)
// ============================================================================

pub fn solve_truth(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // Family 1: Self-referential islander conditional (`岛民A说：“如果我是骑士，那么今天下雨。”`)
    if (body.contains("如果我是骑士") || body.contains("如果我是诚实"))
        && (body.contains("无赖") || body.contains("说谎") || body.contains("假话"))
    {
        if let Some(ans) = solve_self_referential_conditional(&body) {
            return Some(ans);
        }
        truth_miss(
            prompt,
            "self_referential",
            "conditional phrasing did not parse",
        );
    }

    // Family 2: WhaleTown Port Captain Interrogation (`诚实船长` / `说谎卧底` — 136 live exams!)
    if body.contains("诚实船长") && body.contains("卧底") {
        if let Some(ans) = solve_captain_truth(&body) {
            return Some(ans);
        }
        truth_miss(
            prompt,
            "captain",
            "captain statements did not parse to a unique answer",
        );
    }

    // Family 3: General Knights/Knaves & Classic `甲乙丙丁` Truth/Liar Statements
    if body.contains("说谎")
        || body.contains("假话")
        || body.contains("真话")
        || body.contains("诚实")
        || body.contains("骑士")
        || body.contains("无赖")
        || body.contains("骗子")
    {
        if let Some(ans) = solve_general_truth_table(&body) {
            return Some(ans);
        }
        truth_miss(
            prompt,
            "general_table",
            "truth table had no unique solution",
        );
    }

    // Family 4: Propositional Implication / Suspect / Task Selection
    if body.contains("如果") || body.contains("只有") || body.contains("当且仅当") {
        if let Some(ans) = solve_propositional_implication(&body) {
            return Some(ans);
        }
        truth_miss(
            prompt,
            "propositional",
            "propositional phrasing did not parse",
        );
    }

    None
}

/// Diagnostic for a `solve_truth` family miss. The registry treats `None` as "fall through to
/// the next solver / the LLM", so a miss is not an error. This crate has no `tracing` dependency,
/// so `eprintln!` (the style already used in `lib.rs` for registry diagnostics) stands in for
/// `tracing::warn!`; the echoed input is bounded so a long prompt cannot flood the log.
fn truth_miss(prompt: &str, family: &str, why: &str) {
    const MAX_ECHO_CHARS: usize = 80;
    let mut head: String = prompt.chars().take(MAX_ECHO_CHARS).collect();
    if head.chars().count() >= MAX_ECHO_CHARS {
        head.push('…');
    }
    eprintln!("wt-qbank: solve_truth miss [{family}]: {why} | input={head:?}");
}

fn solve_self_referential_conditional(body: &str) -> Option<String> {
    // Speaker S says: "If I am a knight, then P."  (k == (!k || p)) => k=true, p=true!
    // Or: "If I am a knight, then NOT P." => k=true, p=false!
    let quote_re = Regex::new(r#"[“"「]([^”"」]+)[”"」]"#).unwrap();
    let stmt = quote_re.captures(body)?.get(1)?.as_str();
    let then_pos = stmt.find("那么")?;
    let consequent = stmt[then_pos + "那么".len()..]
        .trim()
        .trim_end_matches(['。', '！', '.']);

    let ask_re = Regex::new(r"请问([^？?\n]+)[？?]").unwrap();
    let ask = ask_re
        .captures(body)
        .and_then(|c| c.get(1))
        .map_or("", |m| m.as_str())
        .trim_end_matches('吗');

    if ask.is_empty() {
        return None;
    }
    // Check if consequent directly affirms or negates `ask`
    if consequent == ask {
        return Some("是".to_string());
    }
    if consequent.contains("不") || consequent.contains("没") {
        let stripped = consequent.replace("不", "").replace("没", "");
        if stripped == ask.replace("不", "").replace("没", "") {
            return Some("否".to_string());
        }
    }
    None
}

fn solve_captain_truth(body: &str) -> Option<String> {
    let line_re = Regex::new(r#"(\d+)\s*号\s*「([^」]+)」\s*说[：:]\s*[“"]([^”"]+)[”"]"#).unwrap();
    let mut ids: Vec<u64> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut stmts: Vec<String> = Vec::new();

    for c in line_re.captures_iter(body) {
        ids.push(c.get(1)?.as_str().parse::<u64>().ok()?);
        names.push(c.get(2)?.as_str().to_string());
        stmts.push(c.get(3)?.as_str().to_string());
    }
    let n = names.len();
    if !(2..=8).contains(&n) {
        return None;
    }

    let name_idx: HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    // Optional global count constraint (`经查四人中恰有唯一一位诚实船长` / `恰好有 K 位诚实船长`)
    let mut exact_honest: Option<usize> = None;
    if body.contains("恰有唯一一位诚实船长") || body.contains("只有一位诚实船长")
    {
        exact_honest = Some(1);
    } else if let Some(c) =
        Regex::new(r"经查[^。\n]*?恰有\s*([一二两三四五六\d]+)\s*[位名]诚实船长")
            .unwrap()
            .captures(body)
    {
        exact_honest = Some(parse_cn_or_int(c.get(1)?.as_str())? as usize);
    }

    let bracket_re = Regex::new(r"「([^」]+)」").unwrap();
    let at_least_re = Regex::new(r"至少有\s*([一二两三四五六\d]+)\s*名诚实船长").unwrap();

    let eval_captain_stmt = |speaker_idx: usize, stmt: &str, truth: &[bool]| -> Option<bool> {
        let refs: Vec<usize> = bracket_re
            .captures_iter(stmt)
            .filter_map(|c| name_idx.get(c.get(1)?.as_str()).copied())
            .collect();
        let honest_cnt = truth.iter().filter(|&&b| b).count();

        if stmt.contains("总人数是偶数") {
            return Some(honest_cnt % 2 == 0);
        }
        if stmt.contains("总人数是奇数") {
            return Some(honest_cnt % 2 == 1);
        }
        if let Some(c) = at_least_re.captures(stmt) {
            let k = parse_cn_or_int(c.get(1)?.as_str())? as usize;
            return Some(honest_cnt >= k);
        }

        // Resolve the two people `(a, b)` referenced (either `我` + `「X」` or `「X」` + `「Y」`)
        let (a, b) = if (stmt.starts_with("我与") || stmt.starts_with("我和")) && refs.len() == 1
        {
            (speaker_idx, refs[0])
        } else if refs.len() == 2 {
            (refs[0], refs[1])
        } else {
            return None;
        };

        if stmt.contains("一真一假")
            || stmt.contains("不是同一类人")
            || stmt.contains("身份绝不相同")
        {
            return Some(truth[a] != truth[b]);
        }
        if stmt.contains("身份完全相同") || stmt.contains("是同一类人") {
            return Some(truth[a] == truth[b]);
        }
        if stmt.contains("至少有一人是诚实船长")
            || stmt.contains("至少有一个是诚实船长")
            || stmt.contains("不可能全都在说谎")
        {
            return Some(truth[a] || truth[b]);
        }
        if stmt.contains("至少有一个是说谎卧底")
            || stmt.contains("至少有一人在说谎")
            || stmt.contains("不可能同时都是诚实船长")
        {
            return Some(!truth[a] || !truth[b]);
        }
        if stmt.contains("没有一个是诚实船长") || stmt.contains("全都是说谎的卧底")
        {
            return Some(!truth[a] && !truth[b]);
        }
        None
    };

    let mut solutions: Vec<Vec<bool>> = Vec::new();
    for mask in 0..(1usize << n) {
        let truth: Vec<bool> = (0..n).map(|i| ((mask >> i) & 1) == 1).collect();
        if let Some(req_h) = exact_honest {
            if truth.iter().filter(|&&b| b).count() != req_h {
                continue;
            }
        }
        let mut ok = true;
        for i in 0..n {
            let val = eval_captain_stmt(i, &stmts[i], &truth)?;
            if val != truth[i] {
                ok = false;
                break;
            }
        }
        if ok {
            solutions.push(truth);
        }
    }

    if solutions.is_empty() {
        return None;
    }

    if body.contains("这位诚实船长是谁") || body.contains("仅填船长姓名") {
        let mut cands = HashSet::new();
        for sol in &solutions {
            let mut honest: Vec<&String> = names
                .iter()
                .enumerate()
                .filter(|&(i, _)| sol[i])
                .map(|(_, nm)| nm)
                .collect();
            if honest.len() != 1 {
                return None;
            }
            // 同名船长条目去重：同名只能算一位，否则会误判为唯一解
            honest.sort_unstable();
            honest.dedup();
            if honest.len() != 1 {
                return None;
            }
            cands.insert(honest[0].clone());
        }
        return (cands.len() == 1).then(|| cands.into_iter().next().unwrap());
    }

    if body.contains("全部诚实船长的编号") || body.contains("输出") && body.contains("编号")
    {
        let mut cands = HashSet::new();
        for sol in &solutions {
            let mut sel: Vec<u64> = ids
                .iter()
                .enumerate()
                .filter(|&(i, _)| sol[i])
                .map(|(_, &id)| id)
                .collect();
            sel.sort_unstable();
            if sel.is_empty() {
                continue;
            }
            cands.insert(sel.iter().map(u64::to_string).collect::<Vec<_>>().join(","));
        }
        return (cands.len() == 1).then(|| cands.into_iter().next().unwrap());
    }

    if body.contains("多少名诚实船长") || body.contains("几名诚实船长") {
        let counts: HashSet<usize> = solutions
            .iter()
            .map(|sol| sol.iter().filter(|&&b| b).count())
            .collect();
        return (counts.len() == 1).then(|| counts.into_iter().next().unwrap().to_string());
    }

    None
}

fn solve_general_truth_table(body: &str) -> Option<String> {
    // Classic 3-person `甲乙丙` puzzle without quotes (`甲说乙在说谎，乙说丙在说真话，丙说甲和乙都在说谎`)
    if body.contains('甲')
        && body.contains('乙')
        && body.contains('丙')
        && body.contains("乙在说谎")
        && body.contains("丙在说真话")
        && body.contains("甲和乙都在说谎")
    {
        let mut sols = Vec::new();
        for mask in 0..8usize {
            let a = (mask & 1) != 0;
            let b = (mask & 2) != 0;
            let c = (mask & 4) != 0;
            if (a == !b) && (b == c) && (c == (!a && !b)) {
                sols.push((a, b, c));
            }
        }
        if sols.len() == 1 {
            let (a, b, c) = sols[0];
            let ask = body
                .rsplit_once(['。', '？', '?'])
                .map_or(
                    body,
                    |(head, tail)| if tail.is_empty() { head } else { tail },
                );
            if ask.contains("谁说真话") || ask.contains("谁在说真话") || !ask.contains("多少")
            {
                if a && !b && !c {
                    return Some("甲".to_string());
                }
                if !a && b && !c {
                    return Some("乙".to_string());
                }
                if !a && !b && c {
                    return Some("丙".to_string());
                }
            }
        }
    }

    // Quoted speech extraction: `X说：“...”` (supports `1号`, `甲`/`乙`, `小赵` etc.)
    let speech_re = Regex::new(
        r#"(\d+\s*号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊己A-E])\s*说[：:]\s*[“"「]([^”"」]+)[”"」]"#,
    )
    .unwrap();

    let mut names: Vec<String> = Vec::new();
    let mut stmts: HashMap<String, String> = HashMap::new();
    for c in speech_re.captures_iter(body) {
        let nm = c.get(1)?.as_str().replace(' ', "");
        let st = c.get(2)?.as_str().trim().to_string();
        if !stmts.contains_key(&nm) {
            names.push(nm.clone());
        }
        stmts.insert(nm, st);
    }
    let n = names.len();
    if !(2..=7).contains(&n) {
        return None;
    }

    // Check optional global constraint on number of truth-tellers / liars:
    // e.g. `只有一人说了真话` / `恰好有 2 人说真话` / `只有一人说假话`
    let mut req_truth_count: Option<usize> = None;
    if let Some(c) = Regex::new(
        r"(?:已知|其中)?(?:只有|恰有|恰好有)\s*([一二两三四五\d]+)\s*(?:个人|人|名|位)?(?:说真话|说了真话|是诚实者|是骑士)",
    )
    .unwrap()
    .captures(body)
    {
        req_truth_count = Some(parse_cn_or_int(c.get(1)?.as_str())? as usize);
    } else if let Some(c) = Regex::new(
        r"(?:已知|其中)?(?:只有|恰有|恰好有)\s*([一二两三四五\d]+)\s*(?:个人|人|名|位)?(?:说谎|说了假话|说假话|是说谎者|是无赖|是骗子)",
    )
    .unwrap()
    .captures(body)
    {
        let liars = parse_cn_or_int(c.get(1)?.as_str())? as usize;
        if liars <= n {
            req_truth_count = Some(n - liars);
        }
    }

    let mut valid: Vec<HashMap<String, bool>> = Vec::new();
    for mask in 0..(1usize << n) {
        let mut assign = HashMap::with_capacity(n);
        let mut t_cnt = 0usize;
        for (i, nm) in names.iter().enumerate() {
            let v = ((mask >> i) & 1) == 1;
            if v {
                t_cnt += 1;
            }
            assign.insert(nm.clone(), v);
        }
        if let Some(rc) = req_truth_count {
            if t_cnt != rc {
                continue;
            }
        }
        let mut all_ok = true;
        for nm in &names {
            let val = eval_person_stmt(nm, &stmts[nm], &assign)?;
            if val != assign[nm] {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            valid.push(assign);
        }
    }

    if valid.is_empty() {
        return None;
    }

    let ask_clause = body.rsplit_once(['。', '\n']).map_or(body, |(_, tail)| {
        if tail.trim().is_empty() {
            body
        } else {
            tail
        }
    });

    // 1. Ask specific person's identity (`请问 N号 居民是骑士还是无赖`)
    let who_kind_re = Regex::new(
        r"请问\s*(\d+\s*号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊])\s*(?:位?居民)?是(骑士|诚实者)还是(无赖|说谎者|骗子)",
    )
    .unwrap();
    if let Some(c) = who_kind_re.captures(ask_clause) {
        let target = c.get(1)?.as_str().replace(' ', "");
        let pos_lbl = c.get(2)?.as_str();
        let neg_lbl = c.get(3)?.as_str();
        let vals: HashSet<bool> = valid
            .iter()
            .filter_map(|m| m.get(&target).copied())
            .collect();
        if vals.len() == 1 {
            return Some(
                if vals.into_iter().next().unwrap() {
                    pos_lbl
                } else {
                    neg_lbl
                }
                .to_string(),
            );
        }
        return None;
    }

    // 2. Ask count of liars (`说谎者共有多少` / `无赖共有几` / `骗子共有多少`)
    if Regex::new(
        r"(?:说谎者|无赖|骗子)(?:共有|有)(?:多少|几)|(?:多少|几)[名个位](?:说谎者|无赖|骗子)",
    )
    .unwrap()
    .is_match(ask_clause)
    {
        let counts: HashSet<usize> = valid
            .iter()
            .map(|m| m.values().filter(|&&v| !v).count())
            .collect();
        return (counts.len() == 1).then(|| counts.into_iter().next().unwrap().to_string());
    }

    // 3. Ask count of truth-tellers (`共有多少名骑士` / `诚实者共有多少` / `几人说真话`)
    if Regex::new(
        r"(?:骑士|诚实者)(?:共有|有)(?:多少|几)|(?:多少|几)[名个位人](?:骑士|诚实者|说真话)",
    )
    .unwrap()
    .is_match(ask_clause)
    {
        let counts: HashSet<usize> = valid
            .iter()
            .map(|m| m.values().filter(|&&v| v).count())
            .collect();
        return (counts.len() == 1).then(|| counts.into_iter().next().unwrap().to_string());
    }

    // 4. Ask WHO tells the truth (`谁说真话` / `谁是诚实者` / `谁在说谎`)
    if ask_clause.contains("谁") {
        let want_liar = ask_clause.contains("说谎")
            || ask_clause.contains("假话")
            || ask_clause.contains("无赖")
            || ask_clause.contains("骗子");
        let mut cands = HashSet::new();
        for m in &valid {
            let matched: Vec<&String> = names.iter().filter(|nm| m[*nm] != want_liar).collect();
            if matched.len() == 1 {
                cands.insert(matched[0].clone());
            } else {
                return None;
            }
        }
        return (cands.len() == 1).then(|| cands.into_iter().next().unwrap());
    }

    None
}

fn eval_person_stmt(speaker: &str, raw_stmt: &str, t: &HashMap<String, bool>) -> Option<bool> {
    let st = raw_stmt
        .trim()
        .trim_end_matches(['。', '；', ';', '！', '!'])
        .replace(' ', "");

    let resolve_name = |tok: &str| -> Option<bool> {
        if tok == "我" {
            t.get(speaker).copied()
        } else {
            t.get(tok).copied()
        }
    };

    let is_liar_term = |w: &str| {
        w.contains("无赖") || w.contains("说谎") || w.contains("骗子") || w.contains("假话")
    };

    // 1. Implication: `如果 A 是..., 那么 B 是...`
    let imp_re = Regex::new(
        r"^如果(\d+号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊我])(?:是|在)(骑士|诚实者|无赖|说谎者|骗子|说真话|说谎|说假话)[，,]那么(\d+号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊我])(?:是|在)(骑士|诚实者|无赖|说谎者|骗子|说真话|说谎|说假话)$",
    )
    .unwrap();
    if let Some(c) = imp_re.captures(&st) {
        let va = resolve_name(c.get(1)?.as_str())?;
        let cond_a = if is_liar_term(c.get(2)?.as_str()) {
            !va
        } else {
            va
        };
        let vb = resolve_name(c.get(3)?.as_str())?;
        let cond_b = if is_liar_term(c.get(4)?.as_str()) {
            !vb
        } else {
            vb
        };
        return Some(!cond_a || cond_b);
    }

    // 2. Disjunction: `P 或者 Q`
    if let Some((left, right)) = st.split_once("或者") {
        let l = eval_person_stmt(speaker, left.trim_end_matches(['，', ',']), t)?;
        let r = eval_person_stmt(speaker, right, t)?;
        return Some(l || r);
    }

    // 3. Global counts: `恰好有 K 名骑士/诚实者`, `至多 K 名`, `至少 K 名`
    let true_cnt = t.values().filter(|&&b| b).count() as u64;
    let false_cnt = (t.len() as u64) - true_cnt;
    let cnt_re = Regex::new(
        r"(恰好有?|只有|至多有?|最多有?|至少有?)([一二两三四五六\d]+)(?:名|个|位|人)(骑士|诚实者|说真话|无赖|说谎者|骗子|说谎)",
    )
    .unwrap();
    if let Some(c) = cnt_re.captures(&st) {
        let op = c.get(1)?.as_str();
        let k = parse_cn_or_int(c.get(2)?.as_str())?;
        let subject_cnt = if is_liar_term(c.get(3)?.as_str()) {
            false_cnt
        } else {
            true_cnt
        };
        return Some(if op.starts_with("恰好") || op.starts_with("只有") {
            subject_cnt == k
        } else if op.starts_with("至多") || op.starts_with("最多") {
            subject_cnt <= k
        } else {
            subject_cnt >= k
        });
    }

    // 4. Pairwise statements (`A和B...` / `A与B...`)
    let pair_re = Regex::new(
        r"^(\d+号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊我])[和与](\d+号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊我])(.+)$",
    )
    .unwrap();
    if let Some(c) = pair_re.captures(&st) {
        let a = resolve_name(c.get(1)?.as_str())?;
        let b = resolve_name(c.get(2)?.as_str())?;
        let pred = c.get(3)?.as_str();

        if pred.contains("不是同一类人") || pred.contains("一真一假") {
            return Some(a != b);
        }
        if pred.contains("是同一类人") || pred.contains("身份相同") {
            return Some(a == b);
        }
        if pred.contains("至少有一") {
            return Some(if is_liar_term(pred) { !a || !b } else { a || b });
        }
        if pred.contains("恰好有一") || pred.contains("恰有一") {
            return Some(a != b);
        }
        if pred.contains("都") || pred.contains("均") {
            return Some(if is_liar_term(pred) { !a && !b } else { a && b });
        }
    }

    // 5. Single-person assertion (`X是骑士` / `X在说谎` / `X不是诚实者`)
    let single_re = Regex::new(
        r"^(\d+号|小[\u{4e00}-\u{9fff}]|[甲乙丙丁戊我])(不是|不在|是|在)(骑士|诚实者|无赖|说谎者|骗子|说真话|说谎|说假话)$",
    )
    .unwrap();
    if let Some(c) = single_re.captures(&st) {
        let v = resolve_name(c.get(1)?.as_str())?;
        let neg_copula = c.get(2)?.as_str().starts_with('不');
        let base = if is_liar_term(c.get(3)?.as_str()) {
            !v
        } else {
            v
        };
        return Some(if neg_copula { !base } else { base });
    }

    None
}

fn solve_propositional_implication(body: &str) -> Option<String> {
    static CAND_RE1: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static CAND_RE2: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let cand_re1 = CAND_RE1.get_or_init(|| Regex::new(r"([A-F](?:、[A-F]){2,5})").unwrap());
    let cand_re2 = CAND_RE2.get_or_init(|| Regex::new(r"([甲乙丙丁戊](?:、[甲乙丙丁戊]){2,4})").unwrap());

    let names: Vec<String> = if let Some(c) = cand_re1.captures(body) {
        c.get(1)?
            .as_str()
            .split('、')
            .map(|s| s.trim().to_string())
            .collect()
    } else if let Some(c) = cand_re2.captures(body) {
        c.get(1)?
            .as_str()
            .split('、')
            .map(|s| s.trim().to_string())
            .collect()
    } else {
        return None;
    };
    if names.len() < 3 {
        return None;
    }

    enum PropRule {
        Imp(usize, bool, usize, bool),
        Iff(usize, usize),
    }

    let idx_of = |s: &str| -> Option<usize> { names.iter().position(|x| x == s) };
    let mut rules: Vec<PropRule> = Vec::new();
    let mut fixed: HashMap<usize, bool> = HashMap::new();

    // ① 如果 (不)? (选)? A (不是|是)? ..., 那么 ... (不)? (选|是)? B (不是)?
    let imp_re = Regex::new(
        r"如果\s*(不)?\s*(?:选|被选)?\s*([甲乙丙丁戊A-F])\s*(不是|是)?\s*(?:罪犯|入选)?[^，。；\n]{0,6}?[，,]\s*那么\s*(?:一定|必然|则)?\s*(不)?\s*(?:选|是)?\s*([甲乙丙丁戊A-F])\s*(不是)?",
    )
    .unwrap();
    for c in imp_re.captures_iter(body) {
        let Some(a) = idx_of(c.get(2)?.as_str()) else {
            continue;
        };
        let Some(b) = idx_of(c.get(5)?.as_str()) else {
            continue;
        };
        let a_val = c.get(1).is_none() && c.get(3).map_or(true, |m| m.as_str() != "不是");
        let b_val = c.get(4).is_none() && c.get(6).is_none();
        rules.push(PropRule::Imp(a, a_val, b, b_val));
    }

    // ② 只有 Q (不是)?是罪犯，P 才是罪犯  =>  P -> Q
    let only_if_re = Regex::new(
        r"只有\s*([甲乙丙丁戊A-F])\s*(不是)?\s*(?:是)?罪犯[，,]\s*([甲乙丙丁戊A-F])\s*才是罪犯",
    )
    .unwrap();
    for c in only_if_re.captures_iter(body) {
        let Some(q) = idx_of(c.get(1)?.as_str()) else {
            continue;
        };
        let Some(p) = idx_of(c.get(3)?.as_str()) else {
            continue;
        };
        let q_val = c.get(2).is_none();
        rules.push(PropRule::Imp(p, true, q, q_val));
    }

    // ③ 选 A 当且仅当 选 B
    let iff_re = Regex::new(r"选\s*([甲乙丙丁戊A-F])\s*当且仅当\s*选\s*([甲乙丙丁戊A-F])").unwrap();
    for c in iff_re.captures_iter(body) {
        let Some(a) = idx_of(c.get(1)?.as_str()) else {
            continue;
        };
        let Some(b) = idx_of(c.get(2)?.as_str()) else {
            continue;
        };
        rules.push(PropRule::Iff(a, b));
    }

    // ④ Known facts
    let fact_false_re = Regex::new(
        r"(?:最终已知|已知|现已确证|确证|已确定)[^。；\n]{0,10}?(?:没有选|未选|不选|没选)\s*([甲乙丙丁戊A-F])",
    )
    .unwrap();
    for c in fact_false_re.captures_iter(body) {
        if let Some(i) = idx_of(c.get(1)?.as_str()) {
            fixed.insert(i, false);
        }
    }
    let fact_true_re =
        Regex::new(r"(?:最终已知|已知|现已确证|确证)[^。；\n]{0,10}?选了\s*([甲乙丙丁戊A-F])")
            .unwrap();
    for c in fact_true_re.captures_iter(body) {
        if let Some(i) = idx_of(c.get(1)?.as_str()) {
            fixed.insert(i, true);
        }
    }
    let fact_crim_re = Regex::new(r"确证\s*([甲乙丙丁戊A-F])\s*(不是)?\s*是?罪犯").unwrap();
    for c in fact_crim_re.captures_iter(body) {
        if let Some(i) = idx_of(c.get(1)?.as_str()) {
            fixed.insert(i, c.get(2).is_none());
        }
    }

    if rules.is_empty() && fixed.is_empty() {
        return None;
    }

    let n = names.len();
    let mut sols: Vec<Vec<bool>> = Vec::new();
    for mask in 0..(1usize << n) {
        let assign: Vec<bool> = (0..n).map(|i| ((mask >> i) & 1) == 1).collect();
        if fixed.iter().any(|(&k, &v)| assign[k] != v) {
            continue;
        }
        let ok = rules.iter().all(|r| match *r {
            PropRule::Imp(a, av, b, bv) => assign[a] != av || assign[b] == bv,
            PropRule::Iff(a, b) => assign[a] == assign[b],
        });
        if ok {
            sols.push(assign);
        }
    }
    if sols.is_empty() {
        return None;
    }

    let ask_crim_re = Regex::new(r"([甲乙丙丁戊A-F])\s*是不是罪犯").unwrap();
    if let Some(c) = ask_crim_re.captures(body) {
        let target = idx_of(c.get(1)?.as_str())?;
        let vals: HashSet<bool> = sols.iter().map(|s| s[target]).collect();
        if vals.len() == 1 {
            return Some(
                if vals.into_iter().next().unwrap() {
                    "是"
                } else {
                    "否"
                }
                .to_string(),
            );
        }
    }
    if body.contains("选中了几项") || body.contains("选了几项") || body.contains("共选中")
    {
        let counts: HashSet<usize> = sols
            .iter()
            .map(|s| s.iter().filter(|&&b| b).count())
            .collect();
        if counts.len() == 1 {
            return Some(counts.into_iter().next().unwrap().to_string());
        }
    }
    None
}

// ============================================================================
// 9. solve_bin_packing: Truck Capacity, Exact Bin Packing & Ship Knapsack
// ============================================================================

pub fn solve_bin_packing(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // 1. Constrained Ship Cargo Knapsack (`筹备远航装船...最大载重...采购本金上限`)
    if body.contains("筹备远航装船") && body.contains("最大载重") && body.contains("本金上限")
    {
        if let Some(ans) = solve_ship_knapsack(&body) {
            return Some(ans);
        }
    }

    // 2. Remaining Truck Box Capacity (`最大负重为 M...已装有 L...每箱重 P...最多还能再装几箱`)
    if (body.contains("最大负重") || body.contains("最大载重")) && body.contains("还能再装")
    {
        let mx_re = Regex::new(r"最大(?:负重|载重)为?\s*(\d+)").unwrap();
        let cur_re = Regex::new(r"已(?:装有|载有)\s*(\d+)").unwrap();
        let box_re = Regex::new(r"每箱[^0-9\n]{0,12}?重\s*(\d+)").unwrap();
        if let (Some(mc), Some(bc)) = (mx_re.captures(&body), box_re.captures(&body)) {
            let mx = mc.get(1)?.as_str().parse::<u64>().ok()?;
            let cur = cur_re
                .captures(&body)
                .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())
                .unwrap_or(0);
            let per = bc.get(1)?.as_str().parse::<u64>().ok()?;
            if per > 0 {
                return Some((mx.saturating_sub(cur) / per).to_string());
            }
        }
    }

    // 3. Multi-item 1D Bin Packing (`最少需要几趟/几箱/几辆/几艘`) or Bulk Total Weight Trips
    let asks_min_bins =
        Regex::new(r"(?:最少|至少)[^？?。\n]{0,12}?(?:多少|几)\s*(?:趟|箱|辆|艘|次|个箱子|个货箱)")
            .unwrap()
            .is_match(&body);
    if !asks_min_bins {
        return None;
    }

    let cap_re = Regex::new(
        r"(?:每(?:辆车?|艘船?|箱|趟|次)(?:最多|最大)?(?:载重|负重|可装|能装|限载|容量为?)|最大(?:载重|负重|容量)为?|容量为?)\s*(\d+)\s*(?:吨|千克|公斤|单位|斤)?",
    )
    .unwrap();
    let cap = cap_re
        .captures(&body)
        .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())?;
    if cap == 0 {
        return None;
    }

    // Check explicit list of item weights (`重量分别为 4, 8, 1, 4, 2, 1` or `重分别为：...`)
    let list_re =
        Regex::new(r"(?:重量|重|体积|大小)分别为[：:]?\s*([0-9,，、\s吨千克公斤单位]+)").unwrap();
    if let Some(lc) = list_re.captures(&body) {
        let num_re = Regex::new(r"\d+").unwrap();
        let weights: Vec<u64> = num_re
            .find_iter(lc.get(1)?.as_str())
            .filter_map(|m| m.as_str().parse::<u64>().ok())
            .filter(|&w| w > 0)
            .collect();
        if weights.len() >= 2 && weights.iter().all(|&w| w <= cap) {
            return Some(min_bins_exact_or_ffd(&weights, cap).to_string());
        }
    }

    // Check bulk total cargo weight (`共 W 吨货物，每辆车最多装 C 吨，至少需要几辆/几趟`)
    let tot_w_re = Regex::new(r"(?:共有|共|一批|总重)\s*(\d+)\s*(?:吨|千克|公斤|单位)").unwrap();
    if let Some(tc) = tot_w_re.captures(&body) {
        let total_w = tc.get(1)?.as_str().parse::<u64>().ok()?;
        if total_w > 0 && !body.contains("分装时最后剩") {
            return Some(((total_w + cap - 1) / cap).to_string());
        }
    }

    None
}

/// First-Fit Decreasing (FFD) + exact Branch-and-Bound solver for `N <= 18` items.
pub fn min_bins_exact_or_ffd(weights: &[u64], cap: u64) -> usize {
    if weights.is_empty() {
        return 0;
    }
    let mut sorted = weights.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));

    // Upper bound via First-Fit Decreasing (FFD)
    let mut ffd_bins: Vec<u64> = Vec::new();
    for &w in &sorted {
        if let Some(bin) = ffd_bins.iter_mut().find(|&&mut rem| rem >= w) {
            *bin -= w;
        } else {
            ffd_bins.push(cap - w);
        }
    }
    let mut best = ffd_bins.len();
    let total_sum: u64 = sorted.iter().sum();
    let lower_bound = ((total_sum + cap - 1) / cap) as usize;
    if best == lower_bound || sorted.len() > 18 {
        return best;
    }

    // Exact branch-and-bound with symmetry breaking for small instances (`N <= 18`)
    fn dfs(idx: usize, items: &[u64], cap: u64, bins: &mut Vec<u64>, best: &mut usize, lb: usize) {
        if bins.len() >= *best || *best == lb {
            return;
        }
        if idx == items.len() {
            *best = bins.len();
            return;
        }
        let w = items[idx];
        let mut tried_rem = u64::MAX;
        for i in 0..bins.len() {
            let rem = bins[i];
            if rem >= w && rem != tried_rem {
                tried_rem = rem;
                bins[i] -= w;
                dfs(idx + 1, items, cap, bins, best, lb);
                bins[i] += w;
                if *best == lb {
                    return;
                }
            }
        }
        if bins.len() + 1 < *best {
            bins.push(cap - w);
            dfs(idx + 1, items, cap, bins, best, lb);
            bins.pop();
        }
    }

    let mut search_bins = Vec::with_capacity(best);
    dfs(0, &sorted, cap, &mut search_bins, &mut best, lower_bound);
    best
}

fn solve_ship_knapsack(body: &str) -> Option<String> {
    let cap_re = Regex::new(r"最大载重\s*(\d+)\s*单位").unwrap();
    let bud_re = Regex::new(r"采购本金上限\s*(\d+)\s*鲸币").unwrap();
    let max_w = cap_re
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<u64>()
        .ok()?;
    let max_c = bud_re
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<u64>()
        .ok()?;

    #[derive(Debug)]
    struct CargoSpec {
        name: String,
        weight: u64,
        cost: u64,
        profit: i64,
        limit: u64,
    }

    let item_re = Regex::new(
        r"「([^」]+)」[：:]\s*(?:占载重|每箱重)\s*(\d+)\s*单位[，、]\s*(?:需垫资|进货价)\s*(\d+)\s*鲸币(?:/箱)?[，、]\s*(?:每箱纯利润|卖出净赚)\s*(\d+)\s*鲸币[^0-9\n]{0,8}?(\d+)\s*箱",
    )
    .unwrap();

    let items: Vec<CargoSpec> = item_re
        .captures_iter(body)
        .filter_map(|c| {
            Some(CargoSpec {
                name: c.get(1)?.as_str().to_string(),
                weight: c.get(2)?.as_str().parse().ok()?,
                cost: c.get(3)?.as_str().parse().ok()?,
                profit: c.get(4)?.as_str().parse().ok()?,
                limit: c.get(5)?.as_str().parse().ok()?,
            })
        })
        .collect();
    if items.len() < 2 || items.len() > 6 {
        return None;
    }

    // Parse optional pairwise constraints:
    // 1. `「A」箱数 ≤ 「B」箱数` / `「A」的采购箱数不得超过「B」的采购箱数`
    // 2. `若采购了「A」，则必须至少采购 1 箱「B」`
    // 3. `「A」与「B」合计不得超过 K 箱` / `至少采购 K 箱`
    let le_re = Regex::new(r"「([^」]+)」的?采购箱数不得超过「([^」]+)」").unwrap();
    let sum_le_re = Regex::new(
        r"「([^」]+)」[与和]「([^」]+)」[^。\n]{0,12}?(?:合计|总共)不得超过\s*(\d+)\s*箱",
    )
    .unwrap();
    let min_one_re =
        Regex::new(r"「([^」]+)」[^。\n]{0,12}?至少(?:必须)?采购\s*(\d+)\s*箱").unwrap();
    let mutex_re = Regex::new(r"「([^」]+)」[与和]「([^」]+)」不能同时装载").unwrap();

    let find_idx = |nm: &str| items.iter().position(|it| it.name == nm);

    let le_pair = if let Some(c) = le_re.captures(body) {
        Some((find_idx(c.get(1)?.as_str())?, find_idx(c.get(2)?.as_str())?))
    } else {
        None
    };
    let sum_le = if let Some(c) = sum_le_re.captures(body) {
        Some((
            find_idx(c.get(1)?.as_str())?,
            find_idx(c.get(2)?.as_str())?,
            c.get(3)?.as_str().parse::<u64>().ok()?,
        ))
    } else {
        None
    };
    let min_req = if let Some(c) = min_one_re.captures(body) {
        if !body.contains("若采购") {
            Some((
                find_idx(c.get(1)?.as_str())?,
                c.get(2)?.as_str().parse::<u64>().ok()?,
            ))
        } else {
            None
        }
    } else {
        None
    };
    let mutex_pair = if let Some(c) = mutex_re.captures(body) {
        Some((find_idx(c.get(1)?.as_str())?, find_idx(c.get(2)?.as_str())?))
    } else {
        None
    };

    // Guard against unparsed extra constraint clauses!
    if body.contains("此外还必须满足")
        && le_pair.is_none()
        && sum_le.is_none()
        && min_req.is_none()
        && mutex_pair.is_none()
    {
        return None;
    }

    let mut best_profit = 0i64;
    let mut counts = vec![0u64; items.len()];

    fn search(
        idx: usize,
        items: &[CargoSpec],
        max_w: u64,
        max_c: u64,
        cur_w: u64,
        cur_c: u64,
        cur_p: i64,
        counts: &mut [u64],
        le_pair: Option<(usize, usize)>,
        sum_le: Option<(usize, usize, u64)>,
        min_req: Option<(usize, u64)>,
        mutex_pair: Option<(usize, usize)>,
        best: &mut i64,
    ) {
        if idx == items.len() {
            if let Some((a, b)) = le_pair {
                if counts[a] > counts[b] {
                    return;
                }
            }
            if let Some((a, b, lim)) = sum_le {
                if counts[a] + counts[b] > lim {
                    return;
                }
            }
            if let Some((a, mn)) = min_req {
                if counts[a] < mn {
                    return;
                }
            }
            if let Some((a, b)) = mutex_pair {
                if counts[a] > 0 && counts[b] > 0 {
                    return;
                }
            }
            if cur_p > *best {
                *best = cur_p;
            }
            return;
        }
        let spec = &items[idx];
        for k in 0..=spec.limit {
            let nw = cur_w + k * spec.weight;
            let nc = cur_c + k * spec.cost;
            if nw <= max_w && nc <= max_c {
                counts[idx] = k;
                search(
                    idx + 1,
                    items,
                    max_w,
                    max_c,
                    nw,
                    nc,
                    cur_p + (k as i64) * spec.profit,
                    counts,
                    le_pair,
                    sum_le,
                    min_req,
                    mutex_pair,
                    best,
                );
            }
        }
    }

    search(
        0,
        &items,
        max_w,
        max_c,
        0,
        0,
        0,
        &mut counts,
        le_pair,
        sum_le,
        min_req,
        mutex_pair,
        &mut best_profit,
    );
    Some(best_profit.to_string())
}

// ============================================================================
// High-Hit Bonus Structural & Pure-Rust Python Loop Solvers
// ============================================================================

pub fn solve_extra_logic(prompt: &str) -> Option<(String, &'static str)> {
    let raw_no_hdr = strip_header_only(prompt);
    let body = strip_exam_header(prompt);

    // 1. Safe Pure-Rust evaluator for WhaleTown's standard Python loop accumulation quiz (~97 exams!)
    if raw_no_hdr.contains("```python") || raw_no_hdr.contains("Python") {
        if let Some(ans) = eval_safe_python_loop(&raw_no_hdr) {
            return Some((ans, "python_loop"));
        }
    }

    // 2. Dynamic Tax-Loss Warehouse Rollback (`初始库存为...初始损耗/实物税率为...第 K 步`)
    if body.contains("初始库存为")
        && body.contains("初始损耗/实物税率为")
        && body.contains("税损率永久切换为")
    {
        if let Some(ans) = solve_taxloss_rollback(&body) {
            return Some((ans, "taxloss_rollback"));
        }
    }

    // 3. Permutation 6-item constraint solver (`必须同时满足以下全部约束`)
    if body.contains("必须同时满足") && (body.contains("排入") || body.contains("合法排列"))
    {
        if let Some(ans) = solve_permutation_6(&body) {
            return Some((ans, "permutation"));
        }
    }

    // 4. Shipping route Dijkstra (`从起点「A」驶往终点「B」...最低总费用`)
    if body.contains("最低总费用") && (body.contains("航线") || body.contains("水道")) {
        if let Some(ans) = solve_shipping_dijkstra(&body) {
            return Some((ans, "shipping_dijkstra"));
        }
    }

    None
}

fn eval_safe_python_loop(text: &str) -> Option<String> {
    // Matches the exact WhaleTown Python loop family:
    // acc = 0
    // for i in [8, 5, 12, 7, 7]:
    //     if i >= 6:
    //         acc += i * 2  (or i + C, i - C)
    //     else:
    //         acc += i      (or i - C, etc.)
    // print(acc)
    let fence_re = Regex::new(
        r"(?s)```(?:python|py)?\s*\n\s*([A-Za-z_]\w*)\s*=\s*(-?\d+)\s*\n\s*for\s+([A-Za-z_]\w*)\s+in\s*\[([0-9,\s\-]+)\]\s*:\s*\n\s*if\s+([A-Za-z_]\w*)\s*(>=|<=|>|<|==|!=|% *2 *== *0|% *2 *== *1)\s*(-?\d+)?\s*:\s*\n\s*([A-Za-z_]\w*)\s*(\+=|-=)\s*([^\n]+)\n\s*else\s*:\s*\n\s*([A-Za-z_]\w*)\s*(\+=|-=)\s*([^\n]+)\n\s*print\(\s*([A-Za-z_]\w*)\s*\)\s*\n?```",
    )
    .unwrap();

    let c = fence_re.captures(text)?;
    let acc_name = c.get(1)?.as_str();
    let mut acc = c.get(2)?.as_str().parse::<i64>().ok()?;
    let var_name = c.get(3)?.as_str();
    let list_str = c.get(4)?.as_str();
    let cond_var = c.get(5)?.as_str();
    let op = c.get(6)?.as_str().replace(' ', "");
    let rhs_opt = c.get(7).and_then(|m| m.as_str().parse::<i64>().ok());
    let acc1 = c.get(8)?.as_str();
    let mut_op1 = c.get(9)?.as_str();
    let expr1 = c.get(10)?.as_str().trim();
    let acc2 = c.get(11)?.as_str();
    let mut_op2 = c.get(12)?.as_str();
    let expr2 = c.get(13)?.as_str().trim();
    let printed = c.get(14)?.as_str();

    if cond_var != var_name || acc1 != acc_name || acc2 != acc_name || printed != acc_name {
        return None;
    }

    let eval_rhs = |expr: &str, v: i64| -> Option<i64> {
        let e = expr.replace(' ', "");
        if e == var_name {
            return Some(v);
        }
        if let Ok(k) = e.parse::<i64>() {
            return Some(k);
        }
        if let Some(rest) = e.strip_prefix(&format!("{var_name}*")) {
            return Some(v * rest.parse::<i64>().ok()?);
        }
        if let Some(rest) = e.strip_prefix(&format!("{var_name}+")) {
            return Some(v + rest.parse::<i64>().ok()?);
        }
        if let Some(rest) = e.strip_prefix(&format!("{var_name}-")) {
            return Some(v - rest.parse::<i64>().ok()?);
        }
        if let Some(rest) = e.strip_prefix(&format!("{var_name}//")) {
            let d = rest.parse::<i64>().ok()?;
            return (d != 0).then(|| v.div_euclid(d));
        }
        None
    };

    for tok in list_str.split(',') {
        let v = tok.trim().parse::<i64>().ok()?;
        let cond = match op.as_str() {
            ">=" => v >= rhs_opt?,
            "<=" => v <= rhs_opt?,
            ">" => v > rhs_opt?,
            "<" => v < rhs_opt?,
            "==" => v == rhs_opt?,
            "!=" => v != rhs_opt?,
            "%2==0" => v.rem_euclid(2) == 0,
            "%2==1" => v.rem_euclid(2) == 1,
            _ => return None,
        };
        let (mop, expr) = if cond {
            (mut_op1, expr1)
        } else {
            (mut_op2, expr2)
        };
        let val = eval_rhs(expr, v)?;
        if mop == "+=" {
            acc += val;
        } else {
            acc -= val;
        }
    }

    Some(acc.to_string())
}

fn solve_taxloss_rollback(body: &str) -> Option<String> {
    let init = Regex::new(r"初始库存为\s*(\d+)\s*单位")
        .unwrap()
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<i64>()
        .ok()?;
    let rate0 = Regex::new(r"初始损耗/实物税率为\s*(\d+(?:\.\d+)?)\s*%")
        .unwrap()
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<f64>()
        .ok()?;
    let thr = Regex::new(r"严格超过\s*(\d+)\s*单位")
        .unwrap()
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<i64>()
        .ok()?;
    let rate1 = Regex::new(r"税损率永久切换为\s*(\d+(?:\.\d+)?)\s*%")
        .unwrap()
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<f64>()
        .ok()?;

    // 1. Void / rollback directives (`单据作废` / `系抄录错行` / `从未发生` / `从流水中删去`)
    let void_re1 =
        Regex::new(r"「?第\s*(\d+)\s*步」?(?:单据作废|系抄录错行|从未发生|撤销|作废|错行)")
            .unwrap();
    let void_re2 = Regex::new(r"把第\s*(\d+)\s*步从流水中删去").unwrap();
    let void_step = void_re1
        .captures(body)
        .or_else(|| void_re2.captures(body))
        .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok());

    // 2. Quantity replacement directives (`并非 A 单位而是 B 单位` / `实际应为 B 单位` / `数量改为 B 单位`)
    let repl_re1 =
        Regex::new(r"第\s*(\d+)\s*步[^。\n]*?并非\s*\d+\s*单位\s*而是\s*(\d+)\s*单位").unwrap();
    let repl_re2 =
        Regex::new(r"第\s*(\d+)\s*步[^。\n]*?(?:实际应为|数量改为)\s*(\d+)\s*单位").unwrap();
    let replace_step: Option<(u64, i64)> = repl_re1
        .captures(body)
        .or_else(|| repl_re2.captures(body))
        .and_then(|c| {
            let s_idx = c.get(1)?.as_str().parse::<u64>().ok()?;
            let new_val = c.get(2)?.as_str().parse::<i64>().ok()?;
            Some((s_idx, new_val))
        });

    // Defensive safety guard: if any post-audit amendment keyword/bracket exists in body
    // and neither `void_step` nor `replace_step` parsed it, return `None` so LLM handles it!
    let has_amendment_marker = body.contains('【')
        || [
            "更正",
            "修订",
            "回滚",
            "笔误",
            "作废",
            "错行",
            "撤销",
            "登记有误",
        ]
        .iter()
        .any(|kw| body.contains(kw));
    if has_amendment_marker && void_step.is_none() && replace_step.is_none() {
        return None;
    }

    let step_re = Regex::new(r"(?m)^\s*第\s*(\d+)\s*步[：:]\s*([^\n]+)").unwrap();
    let mut steps: Vec<(u64, String)> = step_re
        .captures_iter(body)
        .filter_map(|c| {
            Some((
                c.get(1)?.as_str().parse::<u64>().ok()?,
                c.get(2)?.as_str().trim().to_string(),
            ))
        })
        .collect();
    if steps.is_empty() {
        return None;
    }
    steps.sort_by_key(|&(idx, _)| idx);

    let add_num_re = Regex::new(r"\+?\s*(\d+)\s*单位").unwrap();
    let out_num_re = Regex::new(r"(?:出库|出仓|发运|调拨出)[^0-9\n]{0,8}?(\d+)\s*单位").unwrap();
    let frac_re =
        Regex::new(r"([一二三四五六七八九十\d]+)分之([一二三四五六七八九十\d]+)").unwrap();

    let mut stock = init;
    let mut rate = rate0 / 100.0;
    for (idx, st) in steps {
        if void_step == Some(idx) {
            continue;
        }
        let override_qty = replace_step
            .filter(|&(r_idx, _)| r_idx == idx)
            .map(|(_, q)| q);
        let is_in = (st.contains("入库")
            || st.contains("收购")
            || st.contains("到港")
            || st.contains("卸货"))
            && !(st.contains("出库") || st.contains("出仓") || st.contains("发运"));
        if is_in {
            let n = match override_qty {
                Some(q) => q,
                None => add_num_re
                    .captures(&st)?
                    .get(1)?
                    .as_str()
                    .parse::<i64>()
                    .ok()?,
            };
            stock += n;
        } else if let Some(oc) = out_num_re.captures(&st) {
            let n = match override_qty {
                Some(q) => q,
                None => oc.get(1)?.as_str().parse::<i64>().ok()?,
            };
            stock -= n;
        } else if st.contains("实物税") || st.contains("盘点扣减") || st.contains("损耗率")
        {
            if override_qty.is_some() {
                return None;
            }
            stock -= ((stock as f64) * rate).floor() as i64;
        } else if let Some(fc) = frac_re.captures(&st) {
            if override_qty.is_some() {
                return None;
            }
            let den = parse_cn_or_int(fc.get(1)?.as_str())? as f64;
            let num = parse_cn_or_int(fc.get(2)?.as_str())? as f64;
            stock -= ((stock as f64) * num / den).floor() as i64;
        } else {
            return None;
        }
        if stock > thr {
            rate = rate1 / 100.0;
        }
    }
    Some(stock.to_string())
}

fn solve_permutation_6(body: &str) -> Option<String> {
    let grp_re = Regex::new(r"（([^）]{5,40})）").unwrap();
    let mut items: Vec<String> = Vec::new();
    for c in grp_re.captures_iter(body) {
        let parts: Vec<String> = c
            .get(1)?
            .as_str()
            .split(['、', ',', '，'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if (4..=7).contains(&parts.len()) && parts.iter().all(|p| p.chars().count() <= 2) {
            items = parts;
            break;
        }
    }
    if items.is_empty() {
        return None;
    }

    enum PermConstraint {
        Adj(usize, usize),
        NotAdj(usize, usize),
        AbsDiffEq(usize, usize, usize),
        AbsDiffGe(usize, usize, usize),
        Before(usize, usize),
        Between(usize, usize, usize), // mid between a and b
        Even(usize),
        Odd(usize),
        At(usize, usize),    // item == 1-based pos
        NotAt(usize, usize), // item != 1-based pos
    }

    let idx_of = |nm: &str| items.iter().position(|x| x == nm);
    let br_re = Regex::new(r"「([^」]+)」").unwrap();
    let paren_strip = Regex::new(r"[（(][^）)]*[）)]").unwrap();
    let num_re = Regex::new(r"\d+").unwrap();
    let anchor_before_re = Regex::new(r"^\s*(?:在|于)?\s*「[^」]+」(?:的)?(?:前面|之前)").unwrap();
    let anchor_after_re = Regex::new(r"^\s*(?:在|于)?\s*「[^」]+」(?:的)?(?:后面|之后)").unwrap();

    let mut rule_lines = 0usize;
    let mut cons = Vec::new();
    for raw_line in body.lines() {
        let line = raw_line.trim();
        let is_rule = line.chars().next().map_or(false, |c| c.is_ascii_digit())
            && (line.contains(')') || line.contains('）'));
        if !is_rule {
            continue;
        }
        rule_lines += 1;
        let clean = paren_strip.replace_all(line, "");
        // Strip leading rule number `1)`
        let after_num = clean
            .find([')', '）'])
            .map_or(clean.as_ref(), |p| &clean[p + 1..]);
        let refs: Vec<usize> = br_re
            .captures_iter(after_num)
            .filter_map(|c| idx_of(c.get(1)?.as_str()))
            .collect();
        if refs.is_empty() {
            return None;
        }

        // Check adjacency clause-locally so e.g. `「E」须与「B」相邻停放，中间不能夹着其他对象`
        // does NOT misclassify `"中间不能夹着"` as `NotAdj`!
        let adj_clause = after_num.split(['，', ',', '；', ';', '。']).find(|cl| {
            cl.contains("紧挨") || cl.contains("紧邻") || cl.contains("相邻") || cl.contains("隔壁")
        });

        let has_neg = after_num.contains("不允许")
            || after_num.contains("不得")
            || after_num.contains("不能")
            || after_num.contains("严禁")
            || after_num.contains("不可")
            || after_num.contains("不准");

        if let Some(cl) = adj_clause.filter(|_| refs.len() == 2) {
            if cl.contains("严禁")
                || cl.contains("不得")
                || cl.contains("不允许")
                || cl.contains("不能")
                || cl.contains("不可")
                || cl.contains("不准")
                || cl.contains("不与")
                || cl.contains("不和")
            {
                cons.push(PermConstraint::NotAdj(refs[0], refs[1]));
            } else {
                cons.push(PermConstraint::Adj(refs[0], refs[1]));
            }
        } else if (after_num.contains("夹着") || after_num.contains("隔着"))
            && (after_num.contains("不能")
                || after_num.contains("不得")
                || after_num.contains("严禁")
                || after_num.contains("不允许"))
            && num_re.find(after_num).is_none()
            && refs.len() == 2
        {
            cons.push(PermConstraint::Adj(refs[0], refs[1]));
        } else if after_num.contains("至少") && after_num.contains("隔开") && refs.len() == 2 {
            let k: usize = num_re.find(after_num)?.as_str().parse().ok()?;
            cons.push(PermConstraint::AbsDiffGe(refs[0], refs[1], k + 1));
        } else if (after_num.contains("隔开") || after_num.contains("夹着")) && refs.len() == 2
        {
            let k: usize = num_re.find(after_num)?.as_str().parse().ok()?;
            cons.push(PermConstraint::AbsDiffEq(refs[0], refs[1], k + 1));
        } else if (after_num.contains("差值") || after_num.contains("之差")) && refs.len() == 2
        {
            let k: usize = num_re.find(after_num)?.as_str().parse().ok()?;
            cons.push(PermConstraint::AbsDiffEq(refs[0], refs[1], k));
        } else if after_num.contains("分居") && refs.len() == 3 {
            cons.push(PermConstraint::Between(refs[2], refs[0], refs[1]));
        } else if (after_num.contains("夹在")
            || after_num.contains("之间")
            || after_num.contains("中间"))
            && refs.len() == 3
        {
            cons.push(PermConstraint::Between(refs[0], refs[1], refs[2]));
        } else if (after_num.contains("严格小于")
            || after_num.contains("先于")
            || after_num.contains("早于"))
            && refs.len() == 2
        {
            // Transitive verb between A and B (`「丑」的编号必须严格小于「巳」`): A is ALWAYS subject, B is anchor!
            if has_neg {
                cons.push(PermConstraint::Before(refs[1], refs[0]));
            } else {
                cons.push(PermConstraint::Before(refs[0], refs[1]));
            }
        } else if (after_num.contains("严格大于")
            || after_num.contains("晚于")
            || after_num.contains("后于"))
            && refs.len() == 2
        {
            // Transitive verb between A and B (`「丑」的编号必须严格大于「巳」`): A > B!
            if has_neg {
                cons.push(PermConstraint::Before(refs[0], refs[1]));
            } else {
                cons.push(PermConstraint::Before(refs[1], refs[0]));
            }
        } else if (after_num.contains("之前") || after_num.contains("前面")) && refs.len() == 2
        {
            // Distinguish subject-first (`把「X」放在「Y」前面` / `「X」排在「Y」之前`)
            // vs spatial anchor-first (`「Y」的前面不能放「X」` / `在「Y」之前安排「X」`):
            let anchor_first = anchor_before_re.is_match(after_num);
            let (subj, anchor) = if anchor_first {
                (refs[1], refs[0])
            } else {
                (refs[0], refs[1])
            };
            if has_neg {
                cons.push(PermConstraint::Before(anchor, subj));
            } else {
                cons.push(PermConstraint::Before(subj, anchor));
            }
        } else if (after_num.contains("之后") || after_num.contains("后面")) && refs.len() == 2
        {
            let anchor_first = anchor_after_re.is_match(after_num);
            let (subj, anchor) = if anchor_first {
                (refs[1], refs[0])
            } else {
                (refs[0], refs[1])
            };
            if has_neg {
                cons.push(PermConstraint::Before(subj, anchor));
            } else {
                cons.push(PermConstraint::Before(anchor, subj));
            }
        } else if after_num.contains("偶数") && refs.len() == 1 {
            if after_num.contains("不得") || after_num.contains("不能") {
                cons.push(PermConstraint::Odd(refs[0]));
            } else {
                cons.push(PermConstraint::Even(refs[0]));
            }
        } else if after_num.contains("奇数") && refs.len() == 1 {
            if after_num.contains("不得") || after_num.contains("不能") {
                cons.push(PermConstraint::Even(refs[0]));
            } else {
                cons.push(PermConstraint::Odd(refs[0]));
            }
        } else if (after_num.contains("不能放在")
            || after_num.contains("不得放在")
            || after_num.contains("不能排在")
            || after_num.contains("不得排在")
            || after_num.contains("违反规章"))
            && refs.len() == 1
        {
            let k: usize = num_re.find(after_num)?.as_str().parse().ok()?;
            cons.push(PermConstraint::NotAt(refs[0], k));
        } else if (after_num.contains("固定在")
            || after_num.contains("必须排在第")
            || after_num.contains("只能放在第"))
            && refs.len() == 1
        {
            let k: usize = num_re.find(after_num)?.as_str().parse().ok()?;
            cons.push(PermConstraint::At(refs[0], k));
        } else {
            return None;
        }
    }
    if cons.is_empty() || cons.len() != rule_lines {
        return None;
    }

    let n = items.len();
    let mut perm: Vec<usize> = (0..n).collect();
    let mut solutions: Vec<String> = Vec::new();

    fn check_perm(order: &[usize], cons: &[PermConstraint]) -> bool {
        let mut pos = [0usize; 8];
        for (slot, &item) in order.iter().enumerate() {
            pos[item] = slot + 1;
        }
        cons.iter().all(|c| match *c {
            PermConstraint::Adj(a, b) => pos[a].abs_diff(pos[b]) == 1,
            PermConstraint::NotAdj(a, b) => pos[a].abs_diff(pos[b]) != 1,
            PermConstraint::AbsDiffEq(a, b, d) => pos[a].abs_diff(pos[b]) == d,
            PermConstraint::AbsDiffGe(a, b, d) => pos[a].abs_diff(pos[b]) >= d,
            PermConstraint::Before(a, b) => pos[a] < pos[b],
            PermConstraint::Between(m, a, b) => {
                let lo = pos[a].min(pos[b]);
                let hi = pos[a].max(pos[b]);
                lo < pos[m] && pos[m] < hi
            }
            PermConstraint::Even(a) => pos[a] % 2 == 0,
            PermConstraint::Odd(a) => pos[a] % 2 == 1,
            PermConstraint::At(a, k) => pos[a] == k,
            PermConstraint::NotAt(a, k) => pos[a] != k,
        })
    }

    let allow_any = body.contains("任意一个") || body.contains("任一");

    fn permute(
        k: usize,
        arr: &mut [usize],
        items: &[String],
        cons: &[PermConstraint],
        allow_any: bool,
        sols: &mut Vec<String>,
    ) {
        if (allow_any && !sols.is_empty()) || (!allow_any && sols.len() > 1) {
            return;
        }
        if k == arr.len() {
            if check_perm(arr, cons) {
                sols.push(
                    arr.iter()
                        .map(|&i| items[i].as_str())
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
            return;
        }
        for i in k..arr.len() {
            arr.swap(k, i);
            permute(k + 1, arr, items, cons, allow_any, sols);
            arr.swap(k, i);
        }
    }

    permute(0, &mut perm, &items, &cons, allow_any, &mut solutions);
    if allow_any {
        solutions.into_iter().next()
    } else {
        (solutions.len() == 1).then(|| solutions.into_iter().next().unwrap())
    }
}

fn solve_shipping_dijkstra(body: &str) -> Option<String> {
    let ep_re = Regex::new(r"从起点「([^」]+)」驶往终点「([^」]+)」").unwrap();
    let ec = ep_re.captures(body)?;
    let src = ec.get(1)?.as_str();
    let dst = ec.get(2)?.as_str();

    let mut adj: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    let mut add_edge = |a: &str, b: &str, w: i64| {
        adj.entry(a.to_string())
            .or_default()
            .push((b.to_string(), w));
    };

    for c in Regex::new(r"从「([^」]+)」仅可单向驶往「([^」]+)」[^。\n]*?路费\s*(\d+)")
        .unwrap()
        .captures_iter(body)
    {
        add_edge(
            c.get(1)?.as_str(),
            c.get(2)?.as_str(),
            c.get(3)?.as_str().parse().ok()?,
        );
    }
    for c in Regex::new(r"单行水道：「([^」]+)」→「([^」]+)」收费\s*(\d+)")
        .unwrap()
        .captures_iter(body)
    {
        add_edge(
            c.get(1)?.as_str(),
            c.get(2)?.as_str(),
            c.get(3)?.as_str().parse().ok()?,
        );
    }
    for c in Regex::new(r"「([^」]+)」↔「([^」]+)」双向航线每次收费\s*(\d+)")
        .unwrap()
        .captures_iter(body)
    {
        let w: i64 = c.get(3)?.as_str().parse().ok()?;
        let a = c.get(1)?.as_str();
        let b = c.get(2)?.as_str();
        add_edge(a, b, w);
        add_edge(b, a, w);
    }
    for c in Regex::new(r"「([^」]+)」与「([^」]+)」之间双向通航，单程路费\s*(\d+)")
        .unwrap()
        .captures_iter(body)
    {
        let w: i64 = c.get(3)?.as_str().parse().ok()?;
        let a = c.get(1)?.as_str();
        let b = c.get(2)?.as_str();
        add_edge(a, b, w);
        add_edge(b, a, w);
    }
    if !adj.contains_key(src) {
        return None;
    }

    let hub = Regex::new(r"途经中转港「([^」]+)」时可领一次半价凭证")
        .unwrap()
        .captures(body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let surcharge = Regex::new(r"加收\s*(\d+)\s*鲸币")
        .unwrap()
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<i64>().ok())
        .unwrap_or(0);
    let seg_need = Regex::new(r"航程段数达到或超过\s*(\d+)\s*段")
        .unwrap()
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<usize>().ok())
        .unwrap_or(99);

    #[derive(Eq, PartialEq)]
    struct Node {
        cost: i64,
        u: String,
        coupon_ready: bool,
        coupon_used: bool,
        segs: usize,
    }
    impl Ord for Node {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            other.cost.cmp(&self.cost)
        }
    }
    impl PartialOrd for Node {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }

    let mut best: HashMap<(String, bool, bool, usize), i64> = HashMap::new();
    let mut pq = BinaryHeap::new();
    pq.push(Node {
        cost: 0,
        u: src.to_string(),
        coupon_ready: false,
        coupon_used: false,
        segs: 0,
    });
    best.insert((src.to_string(), false, false, 0), 0);

    let mut ans: Option<i64> = None;
    while let Some(Node {
        cost,
        u,
        coupon_ready,
        coupon_used,
        segs,
    }) = pq.pop()
    {
        if best
            .get(&(u.clone(), coupon_ready, coupon_used, segs))
            .copied()
            .unwrap_or(i64::MAX)
            < cost
        {
            continue;
        }
        if u == dst {
            let total = cost
                + if surcharge > 0 && segs >= seg_need {
                    surcharge
                } else {
                    0
                };
            ans = Some(ans.map_or(total, |cur| cur.min(total)));
            continue;
        }
        if let Some(edges) = adj.get(&u) {
            for (v, w) in edges {
                let mut edge_cost = *w;
                let mut next_ready = false;
                let mut next_used = coupon_used;
                if coupon_ready && !coupon_used && hub.as_deref() == Some(u.as_str()) {
                    edge_cost = w / 2;
                    next_used = true;
                }
                if !next_used && hub.as_deref() == Some(v.as_str()) {
                    next_ready = true;
                }
                let next_segs = (segs + 1).min(seg_need);
                let nc = cost + edge_cost;
                let key = (v.clone(), next_ready, next_used, next_segs);
                if nc < best.get(&key).copied().unwrap_or(i64::MAX) {
                    best.insert(key, nc);
                    pq.push(Node {
                        cost: nc,
                        u: v.clone(),
                        coupon_ready: next_ready,
                        coupon_used: next_used,
                        segs: next_segs,
                    });
                }
            }
        }
    }
    ans.map(|v| v.to_string())
}
