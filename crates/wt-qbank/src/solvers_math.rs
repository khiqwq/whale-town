//! Deterministic arithmetic & combinatorics solvers for WhaleTown exams:
//! `solve_lcm`, `solve_snail`, `solve_bundle`, `solve_profit`, `solve_shop`,
//! `solve_incl_excl`, `solve_reverse`, `solve_tiered_fee`, plus high-precision bonus math solvers.

use crate::header::{
    extract_u64s, format_number, parse_cn_or_int, parse_discount_token, strip_exam_header,
};
use regex::Regex;

pub fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

pub fn lcm(a: u64, b: u64) -> u64 {
    if a == 0 || b == 0 {
        0
    } else {
        (a / gcd(a, b)).saturating_mul(b)
    }
}

/// Extended Euclidean algorithm: returns `(g, x, y)` with `a*x + b*y == g == gcd(a, b)`.
fn egcd_i128(a: i128, b: i128) -> (i128, i128, i128) {
    if b == 0 {
        (a, 1, 0)
    } else {
        let (g, x1, y1) = egcd_i128(b, a % b);
        (g, y1, x1 - (a / b) * y1)
    }
}

/// Merge two congruences `x ≡ a1 (mod m1)` and `x ≡ a2 (mod m2)` into
/// `x ≡ residue (mod lcm(m1, m2))`, returning `None` when they are inconsistent
/// or when the combined modulus overflows `u64`.
fn crt_combine(a1: u64, m1: u64, a2: u64, m2: u64) -> Option<(u64, u64)> {
    if m1 == 0 || m2 == 0 {
        return None;
    }
    let g = gcd(m1, m2);
    let diff = a2 as i128 - a1 as i128;
    if diff % (g as i128) != 0 {
        return None;
    }
    let m1g = m1 / g;
    let m2g = m2 / g;
    let modulus = m1g.checked_mul(m2)?;
    // Solve (m1/g) * t ≡ (a2-a1)/g (mod m2/g). No separate `m2g == 1` shortcut:
    // `egcd_i128(m1g % 1, 1)` yields `inv == 1` and `t == 0`, so this general path
    // already returns `(a1.rem_euclid(modulus), modulus)` there.
    let (_, inv, _) = egcd_i128((m1g % m2g) as i128, m2g as i128);
    let t = ((diff / (g as i128)).rem_euclid(m2g as i128) * inv.rem_euclid(m2g as i128))
        % (m2g as i128);
    let residue = ((a1 as i128) + (m1 as i128) * t).rem_euclid(modulus as i128);
    Some((residue as u64, modulus))
}

// ============================================================================
// 1. solve_lcm: Ship / Shuttle Periodic Rendezvous
// ============================================================================

pub fn solve_lcm(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // Case A: Staggered start days `自第 S 天起每 P 天停靠...在第 T 天之后`
    let stag_re = Regex::new(r"自第\s*(\d+)\s*天起每(?:隔)?\s*(\d+)\s*天").unwrap();
    let stag: Vec<(u64, u64)> = stag_re
        .captures_iter(&body)
        .filter_map(|c| {
            let s = c.get(1)?.as_str().parse::<u64>().ok()?;
            let p = c.get(2)?.as_str().parse::<u64>().ok()?;
            (p > 0).then_some((s, p))
        })
        .collect();
    if stag.len() >= 2 {
        let after_re = Regex::new(r"在第\s*(\d+)\s*天之后").unwrap();
        let after_day = after_re
            .captures(&body)
            .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())
            .unwrap_or_else(|| stag.iter().map(|&(s, _)| s).max().unwrap_or(0));
        let inclusive = body.contains("含第") && !body.contains("不含第");
        let start_search = if inclusive {
            after_day.max(1)
        } else {
            after_day.saturating_add(1)
        };
        // Merge every ship's `day ≡ start (mod period)` congruence with CRT instead
        // of scanning day-by-day up to lcm(periods), which can be astronomically
        // large for realistic but coprime schedules.
        let (mut residue, mut modulus) = stag[0];
        for &(start, period) in &stag[1..] {
            let (r, m) = crt_combine(residue, modulus, start, period)?;
            residue = r;
            modulus = m;
        }
        let lower = start_search.max(stag.iter().map(|&(s, _)| s).max().unwrap_or(0));
        let mut candidate = residue as u128;
        if candidate < lower as u128 {
            let step = modulus as u128;
            let k = (lower as u128 - candidate + step - 1) / step;
            candidate += k * step;
        }
        if candidate > u64::MAX as u128 {
            return None;
        }
        return Some(candidate.to_string());
    }

    // Case B: Simultaneous rendezvous `每隔 A 天...每隔 B 天...第 K 天同时...下一次`
    if !(body.contains("同时") || body.contains("同日") || body.contains("同一天"))
        || !(body.contains("每隔") || body.contains("每"))
    {
        return None;
    }

    // Accept both `每隔 A 天` and `每 A 天`, including prompts that mix the two
    // wordings for different ships. A single optional-`隔` regex collects every
    // schedule in one pass instead of falling back only when the first pass is short.
    let iv_re = Regex::new(r"每(?:隔)?\s*([一二两三四五六七八九十\d]+)\s*(?:天|日|小时|分钟)").unwrap();
    let intervals: Vec<u64> = iv_re
        .captures_iter(&body)
        .filter_map(|c| parse_cn_or_int(c.get(1)?.as_str()))
        .filter(|&v| v > 0)
        .collect();
    if intervals.len() < 2 {
        return None;
    }

    // `lcm` saturates on overflow, which would silently emit a wrong "next
    // rendezvous" day; fail like `crt_combine` does instead of guessing.
    let step = intervals
        .iter()
        .try_fold(1u64, |acc, &v| acc.checked_div(gcd(acc, v))?.checked_mul(v))?;
    if step == 0 {
        return None;
    }

    let day_re =
        Regex::new(r"第\s*(\d+)\s*(?:天|日|小时|分钟)[^。\n]{0,16}?(?:同时|同日|恰好|同一天)")
            .unwrap();
    let base_day = day_re
        .captures(&body)
        .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())
        .unwrap_or(0);

    Some((base_day + step).to_string())
}

// ============================================================================
// 2. solve_snail: Mine Elevator / Snail Climbing Well
// ============================================================================

pub fn solve_snail(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);
    let has_scene = body.contains("井")
        || body.contains("升降机")
        || body.contains("蜗牛")
        || body.contains("青蛙")
        || body.contains("深沟");
    let has_motion = body.contains("爬") || body.contains("升") || body.contains("攀");
    let has_slip =
        body.contains("滑") || body.contains("落") || body.contains("退") || body.contains("掉");
    if !(has_scene && has_motion && has_slip) {
        return None;
    }

    let depth_re = Regex::new(r"(?:井深|深|高度?为?)\s*(\d+)\s*(?:米|尺|寸|单位)?").unwrap();
    let up_re = Regex::new(
        r"(?:白天|每次|每小时)[^。，\n]{0,14}?(?:爬升|向上爬|上爬|上升|攀升|爬)\s*(\d+)",
    )
    .unwrap();
    let down_re = Regex::new(
        r"(?:夜间|晚上|夜晚|随后|休息时)[^。，\n]{0,16}?(?:滑落|下滑|滑下|回落|掉下|退回|滑)\s*(\d+)",
    )
    .unwrap();

    let (depth, up, down) = match (
        depth_re
            .captures(&body)
            .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok()),
        up_re
            .captures(&body)
            .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok()),
        down_re
            .captures(&body)
            .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok()),
    ) {
        (Some(d), Some(u), Some(dn)) => (d, u, dn),
        _ => {
            // Safe fallback ONLY on header-stripped body when exactly 3 numbers appear
            let ns = extract_u64s(&body);
            if ns.len() == 3 {
                (ns[0], ns[1], ns[2])
            } else {
                return None;
            }
        }
    };

    if depth == 0 {
        return Some("0".to_string());
    }
    if up >= depth {
        return Some("1".to_string());
    }
    if up <= down {
        return None;
    }
    let net = up - down;
    let rem = depth - up;
    let extra_days = (rem + net - 1) / net;
    Some((1 + extra_days).to_string())
}

// ============================================================================
// 3. solve_bundle: Buy M Get K Free (Paid Count vs Total Cost vs Max Items for Budget)
// ============================================================================

pub fn solve_bundle(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // Special trick in live corpus: merchant cancels buy-get-free and switches to half-price!
    if body.contains("不搞买赠") && body.contains("半价") {
        let p_re = Regex::new(r"原价\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)").unwrap();
        let q_re = Regex::new(r"买了\s*([一二两三四五六七八九十\d]+)\s*[斤件个份串]").unwrap();
        if let (Some(pc), Some(qc)) = (p_re.captures(&body), q_re.captures(&body)) {
            let price = pc.get(1)?.as_str().parse::<f64>().ok()?;
            let qty = parse_cn_or_int(qc.get(1)?.as_str())? as f64;
            return Some(format_number(price * qty * 0.5));
        }
    }

    // Empty-bottle exchange (`K 个空瓶换 M 瓶`)
    if body.contains("空") && body.contains("瓶") && body.contains("换") {
        let ex_re =
            Regex::new(r"(\d+)\s*个?空[^0-9\n]{0,6}?瓶(?:可以|可|能)?换\s*(\d+)\s*瓶").unwrap();
        let buy_re = Regex::new(r"买了\s*(\d+)\s*瓶").unwrap();
        if let (Some(ec), Some(bc)) = (ex_re.captures(&body), buy_re.captures(&body)) {
            let need = ec.get(1)?.as_str().parse::<u64>().ok()?;
            let get = ec.get(2)?.as_str().parse::<u64>().ok()?;
            let n = bc.get(1)?.as_str().parse::<u64>().ok()?;
            if need > get && get > 0 {
                let mut total = n;
                let mut empty = n;
                while empty >= need {
                    let gained = (empty / need) * get;
                    empty = (empty % need) + gained;
                    total += gained;
                }
                return Some(total.to_string());
            }
        }
    }

    // Standard `买 M 送/赠 K`
    let b_re1 = Regex::new(
        r"买满?\s*([一二两三四五六七八九十\d]+)\s*(?:件|串|个|份|箱|瓶|包|斤)?\s*[^（(。，\n]{0,10}?(?:赠送|赠|送)\s*([一二两三四五六七八九十\d]+)",
    )
    .unwrap();
    let caps = b_re1.captures(&body)?;
    let buy = parse_cn_or_int(caps.get(1)?.as_str())?;
    let free = parse_cn_or_int(caps.get(2)?.as_str())?;
    if buy == 0 || free == 0 {
        return None;
    }
    let group_size = buy + free;

    // Unit price extraction
    let price_re1 = Regex::new(
        r"(?:每[串件个份箱瓶包斤]|单价|原价|售价为?)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元|块|币)?",
    )
    .unwrap();
    let price_re2 =
        Regex::new(r"(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)\s*/\s*[串件个份箱瓶包斤]").unwrap();
    let unit_price = price_re1
        .captures(&body)
        .or_else(|| price_re2.captures(&body))
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok());

    // Isolate the final question clause to accurately determine what is being asked!
    let ask_clause = body
        .rsplit_once(['。', '；', '\n'])
        .map_or(body.as_str(), |(_, tail)| tail);

    // Mode B: Given total money budget, ask max items obtained (`带了/有 B 元/鲸币...最多能拿/买/得多少件`)
    let budget_re = Regex::new(
        r"(?:带了|手头有|预算(?:为)?|共有|拿)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)",
    )
    .unwrap();
    let asks_max_items = (ask_clause.contains("最多")
        || ask_clause.contains("一共能拿")
        || ask_clause.contains("共能得"))
        && (ask_clause.contains("件")
            || ask_clause.contains("个")
            || ask_clause.contains("份")
            || ask_clause.contains("串")
            || ask_clause.contains("瓶")
            || ask_clause.contains("箱"));
    if asks_max_items {
        if let (Some(bc), Some(price)) = (budget_re.captures(&body), unit_price) {
            if price > 0.0 {
                let budget = bc.get(1)?.as_str().parse::<f64>().ok()?;
                let can_buy = (budget / price).floor() as u64;
                let bonus = (can_buy / buy) * free;
                return Some((can_buy + bonus).to_string());
            }
        }
    }

    // Mode A: Given target total items `qty`, compute `paid_units` or `paid_units * unit_price`
    let qty_re = Regex::new(
        r"(?:共计|总共需要|总共要|一共要|需要(?:购入|买|拿)?|共需|拿了|买了|购入[^0-9\n]{0,8}?|要买|要拿)\s*(\d+)\s*[^，。？?\n]{0,6}?(?:件|串|个|份|箱|瓶|包|斤)",
    )
    .unwrap();
    let qty = qty_re
        .captures(&body)
        .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())?;

    let groups = qty / group_size;
    let rem = qty % group_size;
    let paid_units = groups * buy + rem.min(buy);

    // Strictly distinguish asking for MONEY vs ITEM COUNT (fixes old `and`/`or` precedence & `鲸币` bug!)
    let asks_money = Regex::new(
        r"(?:多少\s*(?:鲸币|金币|银币|铜币|元|块|钱)|(?:支付|实付|花费|付了?|花|应付)[^？?。]*?(?:多少|几)\s*(?:鲸币|金币|银币|元|钱)?|多少钱|总价|总费用|总金额)",
    )
    .unwrap()
    .is_match(ask_clause)
        && !Regex::new(r"(?:件数|几个|几件|几串|几份|几箱|几瓶|多少[件串个份箱瓶包])")
            .unwrap()
            .is_match(ask_clause);

    let asks_item_count = Regex::new(
        r"(?:件数|几个|几件|几串|几份|几箱|几瓶|多少[件串个份箱瓶包]|付钱购买的?(?:件数|数量))",
    )
    .unwrap()
    .is_match(ask_clause);

    if asks_item_count {
        return Some(paid_units.to_string());
    }
    if asks_money {
        let price = unit_price?;
        return Some(format_number((paid_units as f64) * price));
    }
    if let Some(price) = unit_price {
        return Some(format_number((paid_units as f64) * price));
    }
    Some(paid_units.to_string())
}

// ============================================================================
// 4. solve_profit: Merchant Buy/Sell Net Profit (Fees, Spoilage, Tax, Round-trip, Multi-stage)
// ============================================================================

pub fn solve_profit(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);
    if !(body.contains("净利")
        || body.contains("净赚")
        || body.contains("盈利")
        || body.contains("净收益"))
    {
        return None;
    }

    // Variant A: Round-trip two-leg merchant run (`往返` / `回程` / `返程`)
    if body.contains("回程") || body.contains("返程") || body.contains("往返") {
        if let Some(ans) = solve_roundtrip_profit(&body) {
            return Some(ans);
        }
    }

    // Variant B: Mixed two-ingredient goods sold at uniform price (`10千克核桃和15千克枣混合...`)
    if body.contains("混合") && body.contains("进价") {
        let mix_q = Regex::new(
            r"(\d+(?:\.\d+)?)\s*千克([\u{4e00}-\u{9fff}]{1,5})和\s*(\d+(?:\.\d+)?)\s*千克",
        )
        .unwrap();
        let mix_c = Regex::new(r"进价\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)/千克").unwrap();
        let mix_s =
            Regex::new(r"按每千克\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)(?:出售|卖出|售出)").unwrap();
        if let (Some(qc), Some(sc)) = (mix_q.captures(&body), mix_s.captures(&body)) {
            let costs: Vec<f64> = mix_c
                .captures_iter(&body)
                .filter_map(|c| c.get(1)?.as_str().parse::<f64>().ok())
                .collect();
            if costs.len() >= 2 {
                let q1 = qc.get(1)?.as_str().parse::<f64>().ok()?;
                let q2 = qc.get(3)?.as_str().parse::<f64>().ok()?;
                let sell = sc.get(1)?.as_str().parse::<f64>().ok()?;
                let profit = (q1 + q2) * sell - (q1 * costs[0] + q2 * costs[1]);
                return Some(format_number(profit));
            }
        }
    }

    // Variant C: Single-commodity purchase + fees + spoilage + single/multi-stage selling + tax
    let buy_re1 = Regex::new(
        r"(?:以|按)?(?:每[份件箱斤吨个]|单价)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)?(?:的价格)?[^。；\n]{0,12}?(?:购入|进货|买进|买了|采购了?)\s*(\d+)\s*[份件箱斤吨个]",
    )
    .unwrap();
    let buy_re2 = Regex::new(
        r"(?:购入|进货|买进|买了|采购了?)\s*(\d+)\s*[份件箱斤吨个][^。；\n]{0,16}?(?:进价|单价|每[份件箱斤吨个])\s*(\d+(?:\.\d+)?)",
    )
    .unwrap();

    let (buy_price, buy_qty, buy_end) = if let Some(c) = buy_re1.captures(&body) {
        let m0 = c.get(0)?;
        (
            c.get(1)?.as_str().parse::<f64>().ok()?,
            c.get(2)?.as_str().parse::<u64>().ok()?,
            m0.end(),
        )
    } else if let Some(c) = buy_re2.captures(&body) {
        let m0 = c.get(0)?;
        (
            c.get(2)?.as_str().parse::<f64>().ok()?,
            c.get(1)?.as_str().parse::<u64>().ok()?,
            m0.end(),
        )
    } else {
        return None;
    };

    let after_buy = &body[buy_end..];

    // Sum all fixed transport / port / handling fees without double-counting the same span
    let fee_re = Regex::new(
        r"(?:(?:路费|通行费|运输费|运费|入港费|装卸费|过路费)(?:共|为|是)?\s*(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)?(?:的)?(?:路费|通行费|运输费|运费|入港费|装卸费))",
    )
    .unwrap();
    let mut total_fee = 0.0;
    for fc in fee_re.captures_iter(&body) {
        if let Some(m) = fc.get(1).or_else(|| fc.get(2)) {
            if let Ok(v) = m.as_str().parse::<f64>() {
                total_fee += v;
            }
        }
    }

    // Spoilage / loss (`受潮报废 2 份` / `损耗 3 份` / `坏了 2 份`)
    let spoil_re = Regex::new(
        r"(?:受潮|腐烂|破损|霉变|途中)?(?:报废|损耗|损失|坏了|损毁)\s*(\d+)\s*[份件箱斤吨个]",
    )
    .unwrap();
    let spoiled_qty = spoil_re
        .captures(after_buy)
        .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    if spoiled_qty > buy_qty {
        return None;
    }

    // Check multi-stage selling first (e.g. sell N1 at P1, discount D sell N2, clearance sell N3 at P3)
    let revenue = if let Some(multi_rev) =
        parse_multistage_revenue(after_buy, buy_qty - spoiled_qty)
    {
        multi_rev
    } else {
        let sell_re1 = Regex::new(
            r"(?:以|按)?每[份件箱斤吨个]\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)?[^。；\n]{0,12}?(?:全部)?(?:卖出|售出|售罄|出售|出手|卖光|清仓)",
        )
        .unwrap();
        let sell_re2 =
            Regex::new(r"(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)\s*/\s*[份件箱斤吨个]").unwrap();
        let sell_re3 = Regex::new(
            r"按\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|银币|元)?[^。；\n]{0,10}?(?:清仓|售罄|卖出|售出)",
        )
        .unwrap();

        let sell_price = sell_re1
            .captures(after_buy)
            .or_else(|| sell_re2.captures(after_buy))
            .or_else(|| sell_re3.captures(after_buy))
            .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())?;
        sell_price * ((buy_qty - spoiled_qty) as f64)
    };

    // Transaction tax / commission (`征收 10% 交易税` / `扣除 5% 手续费`)
    let tax_re = Regex::new(
        r"(?:征收|扣除|收取|缴纳)\s*(\d+(?:\.\d+)?)\s*%\s*(?:的)?(?:交易税|手续费|佣金|营业税|税费)",
    )
    .unwrap();
    let tax_pct = tax_re
        .captures(after_buy)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .unwrap_or(0.0);
    let tax = revenue * (tax_pct / 100.0);

    let net = revenue - tax - buy_price * (buy_qty as f64) - total_fee;
    Some(format_number(net))
}

fn parse_multistage_revenue(after_buy: &str, expected_total_qty: u64) -> Option<f64> {
    // Matches e.g. `先以每件220元卖出130件，随后换季打七五折（按220元的75%）卖出50件，最后剩余20件...以每件90元清仓`
    let direct_re = Regex::new(
        r"以每[份件箱斤吨个]\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?(?:的价格)?\s*(?:卖出|售出|清仓(?:处理)?)\s*(\d+)\s*[份件箱斤吨个]",
    )
    .unwrap();
    let rev_clear_re = Regex::new(
        r"(?:剩余|最后)\s*(\d+)\s*[份件箱斤吨个][^。；\n]{0,18}?以每[份件箱斤吨个]\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?(?:清仓|卖出|售出|处理)",
    )
    .unwrap();
    let disc_re = Regex::new(
        r"打\s*([一二三四五六七八九\d.]+\s*折)(?:[（(][^）)]*[）)])?\s*(?:卖出|售出)\s*(\d+)\s*[份件箱斤吨个]",
    )
    .unwrap();

    let mut sold_qty = 0u64;
    let mut total_rev = 0.0;
    let mut first_price: Option<f64> = None;
    let mut stages = 0usize;

    for c in direct_re.captures_iter(after_buy) {
        let p = c.get(1)?.as_str().parse::<f64>().ok()?;
        let q = c.get(2)?.as_str().parse::<u64>().ok()?;
        if first_price.is_none() {
            first_price = Some(p);
        }
        sold_qty += q;
        total_rev += p * (q as f64);
        stages += 1;
    }
    if let Some(c) = disc_re.captures(after_buy) {
        let base_p = first_price?;
        let mult = parse_discount_token(c.get(1)?.as_str())?;
        let q = c.get(2)?.as_str().parse::<u64>().ok()?;
        sold_qty += q;
        total_rev += base_p * mult * (q as f64);
        stages += 1;
    }
    for c in rev_clear_re.captures_iter(after_buy) {
        let q = c.get(1)?.as_str().parse::<u64>().ok()?;
        let p = c.get(2)?.as_str().parse::<f64>().ok()?;
        sold_qty += q;
        total_rev += p * (q as f64);
        stages += 1;
    }

    (stages >= 2 && sold_qty == expected_total_qty).then_some(total_rev)
}

fn solve_roundtrip_profit(body: &str) -> Option<String> {
    let leg_re1 = Regex::new(
        r"(\d+)\s*[份件箱][^（(\n]{0,18}[（(]\s*进价\s*(\d+(?:\.\d+)?)\s*[、,，]\s*售价\s*(\d+(?:\.\d+)?)\s*[）)]",
    )
    .unwrap();
    let leg_re2 = Regex::new(
        r"(?:买进|购入|进货)\s*(\d+)\s*[份件箱][^。；\n]{0,20}?进价\s*(\d+(?:\.\d+)?)[）)]?[^。；\n]{0,45}?(?:每[份件箱]|售价)\s*(\d+(?:\.\d+)?)",
    )
    .unwrap();

    let mut gross = 0.0;
    let mut legs = 0usize;
    for c in leg_re1.captures_iter(body) {
        let q = c.get(1)?.as_str().parse::<f64>().ok()?;
        let b = c.get(2)?.as_str().parse::<f64>().ok()?;
        let s = c.get(3)?.as_str().parse::<f64>().ok()?;
        gross += q * (s - b);
        legs += 1;
    }
    for c in leg_re2.captures_iter(body) {
        let q = c.get(1)?.as_str().parse::<f64>().ok()?;
        let b = c.get(2)?.as_str().parse::<f64>().ok()?;
        let s = c.get(3)?.as_str().parse::<f64>().ok()?;
        gross += q * (s - b);
        legs += 1;
    }
    if legs < 2 {
        return None;
    }

    let fee_re = Regex::new(
        r"(?:(?:路费|通行费|运费)(?:为|是)?\s*(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?(?:的)?(?:路费|通行费|运费))",
    )
    .unwrap();
    let mut fees = 0.0;
    for fc in fee_re.captures_iter(body) {
        if let Some(m) = fc.get(1).or_else(|| fc.get(2)) {
            if let Ok(v) = m.as_str().parse::<f64>() {
                fees += v;
            }
        }
    }
    Some(format_number(gross - fees))
}

// ============================================================================
// 5. solve_shop: Threshold Full-Reduction, Discount Stacking & Two-Plan Checkout
// ============================================================================

pub fn solve_shop(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // Variant 1: WhaleTown Market Two-Plan Non-Stacking Checkout (`两项优惠不可叠加`)
    if body.contains("两项优惠不可叠加") && body.contains("方案一") && body.contains("方案二")
    {
        let p1_re =
            Regex::new(r"满\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)立减\s*(\d+(?:\.\d+)?)").unwrap();
        let p2_re = Regex::new(r"全单\s*([一二三四五六七八九\d.]+\s*折)").unwrap();
        let tot_re =
            Regex::new(r"(?:标价合计|原价合计|总价为?)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)")
                .unwrap();
        if let (Some(c1), Some(c2), Some(ct)) = (
            p1_re.captures(&body),
            p2_re.captures(&body),
            tot_re.captures(&body),
        ) {
            let thr = c1.get(1)?.as_str().parse::<f64>().ok()?;
            let off = c1.get(2)?.as_str().parse::<f64>().ok()?;
            let disc = parse_discount_token(c2.get(1)?.as_str())?;
            let subtotal = ct.get(1)?.as_str().parse::<f64>().ok()?;

            let is_member = (body.contains("是集市会员") || body.contains("持有会员"))
                && !body.contains("不是集市会员")
                && !body.contains("非集市会员")
                && !body.contains("未办理");

            // Note: plan 1 could be `每满` or `单笔满`
            let plan1 = if body.contains("每满") {
                subtotal - (subtotal / thr).floor() * off
            } else if subtotal >= thr {
                subtotal - off
            } else {
                subtotal
            };
            let best = if is_member {
                plan1.min(subtotal * disc)
            } else {
                plan1
            };
            return Some(format_number(best));
        }
    }

    // Variant 2: Cash-coupon return shopping (`购物满200元返50元现金券...买280元...又买60元`)
    if body.contains("现金券") && body.contains("返") {
        let rule_re =
            Regex::new(r"满\s*(\d+(?:\.\d+)?)\s*元?返\s*(\d+(?:\.\d+)?)\s*元?现金券").unwrap();
        let prices_re = Regex::new(r"原价\s*(\d+(?:\.\d+)?)\s*元").unwrap();
        if let Some(rc) = rule_re.captures(&body) {
            let thr = rc.get(1)?.as_str().parse::<f64>().ok()?;
            let coupon = rc.get(2)?.as_str().parse::<f64>().ok()?;
            let items: Vec<f64> = prices_re
                .captures_iter(&body)
                .filter_map(|c| c.get(1)?.as_str().parse::<f64>().ok())
                .collect();
            if items.len() == 2 && thr > 0.0 {
                let first = items[0];
                let earned = if body.contains("每满") {
                    (first / thr).floor() * coupon
                } else if first >= thr {
                    coupon
                } else {
                    0.0
                };
                let second_cash = (items[1] - earned).max(0.0);
                return Some(format_number(first + second_cash));
            }
        }
    }

    // Variant 3: Multi-item cart `N 份 X（单价 P）` or `原价总计 S` / `合计 S` + discount / threshold full-reduction / surcharge
    let pair_re1 =
        Regex::new(r"(\d+)\s*[份件箱个斤][^（(\n]{0,12}[（(]\s*单价\s*(\d+(?:\.\d+)?)").unwrap();
    let pair_re2 = Regex::new(
        r"单价\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?[^。，；\n]{0,10}?(\d+)\s*[份件箱个斤]",
    )
    .unwrap();

    let mut subtotal: Option<f64> = None;
    let pairs1: Vec<(f64, f64)> = pair_re1
        .captures_iter(&body)
        .filter_map(|c| {
            Some((
                c.get(1)?.as_str().parse::<f64>().ok()?,
                c.get(2)?.as_str().parse::<f64>().ok()?,
            ))
        })
        .collect();
    if !pairs1.is_empty() {
        subtotal = Some(pairs1.iter().map(|(q, p)| q * p).sum());
    } else {
        let pairs2: Vec<(f64, f64)> = pair_re2
            .captures_iter(&body)
            .filter_map(|c| {
                Some((
                    c.get(1)?.as_str().parse::<f64>().ok()?,
                    c.get(2)?.as_str().parse::<f64>().ok()?,
                ))
            })
            .collect();
        if !pairs2.is_empty() {
            subtotal = Some(pairs2.iter().map(|(p, q)| p * q).sum());
        }
    }

    // Variant 2.5: Two-category split cart where one category participates in full-reduction and the other
    // explicitly does NOT (`不参与满...减...`), stacked with member/storewide discount + optional unconditional voucher!
    let orig_item_re = Regex::new(r"原价\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)").unwrap();
    let orig_matches: Vec<(usize, f64)> = orig_item_re
        .captures_iter(&body)
        .filter_map(|c| Some((c.get(0)?.end(), c.get(1)?.as_str().parse::<f64>().ok()?)))
        .collect();

    let voucher_re =
        Regex::new(r"(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?(?:的)?无门槛(?:代金|现金|优惠|立减)券")
            .unwrap();
    let voucher_off = voucher_re
        .captures(&body)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())
        .unwrap_or(0.0);

    if body.contains("不参与") || body.contains("除外") || body.contains("不享受") {
        if orig_matches.len() == 2 && body.contains("不参与满") {
            let excl_pos = body.find("不参与满").unwrap_or(usize::MAX);
            // Determine whether the exclusion clause immediately follows item 1 or item 2
            let first_excluded = excl_pos < orig_matches[1].0;
            let (promo_price, excl_price) = if first_excluded {
                (orig_matches[1].1, orig_matches[0].1)
            } else {
                (orig_matches[0].1, orig_matches[1].1)
            };

            let every_re = Regex::new(
                r"每满\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?\s*(?:立)?减\s*(\d+(?:\.\d+)?)",
            )
            .unwrap();
            let single_re = Regex::new(
                r"满\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?\s*(?:立)?减(?:免)?\s*(\d+(?:\.\d+)?)",
            )
            .unwrap();
            let member_disc_re =
                Regex::new(r"(?:折上|会员|全场|打)\s*([一二三四五六七八九\d.]+\s*折)").unwrap();
            let rate = member_disc_re
                .captures(&body)
                .and_then(|c| parse_discount_token(c.get(1)?.as_str()))
                .unwrap_or(1.0);

            let reduce = |val: f64| -> Option<f64> {
                if let Some(em) = every_re.captures(&body) {
                    let thr = em.get(1)?.as_str().parse::<f64>().ok()?;
                    let off = em.get(2)?.as_str().parse::<f64>().ok()?;
                    if thr > 0.0 {
                        return Some(val - (val / thr).floor() * off);
                    }
                } else if let Some(sm) = single_re.captures(&body) {
                    let thr = sm.get(1)?.as_str().parse::<f64>().ok()?;
                    let off = sm.get(2)?.as_str().parse::<f64>().ok()?;
                    return Some(if val >= thr { val - off } else { val });
                }
                None
            };

            let disc_first = body.contains("先打") && body.contains("再满");
            let promo_final = if disc_first {
                reduce(promo_price * rate)?
            } else {
                reduce(promo_price)? * rate
            };
            let excl_final = if body.contains("不享会员") || body.contains("不打折") {
                excl_price
            } else {
                excl_price * rate
            };
            let paid = (promo_final + excl_final - voucher_off).max(0.0);
            return Some(format_number(paid));
        }
        // Any other complex partial-category exclusion -> safely delegate to LLM instead of mis-summing!
        return None;
    }

    // Also support explicit cart subtotal `原价总计 S` / `总计 S 鲸币/金币/元` (or sum of distinct `原价` items) when paired with `满...减`!
    if subtotal.is_none()
        && body.contains("满")
        && body.contains("减")
        && !body.contains("原价总额是多少")
    {
        let tot_re = Regex::new(
            r"(?:原价总计|标价总计|原价合计|标价合计|总计|合计)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)",
        )
        .unwrap();
        if let Some(m) = tot_re.captures_iter(&body).last() {
            subtotal = m.get(1).and_then(|x| x.as_str().parse::<f64>().ok());
        } else if orig_matches.len() == 1 {
            subtotal = Some(orig_matches[0].1);
        } else if orig_matches.len() >= 2 {
            subtotal = Some(orig_matches.iter().map(|(_, p)| *p).sum());
        }
    }

    let mut total = subtotal?;

    // Check discount + full-reduction ordering (`先打 X 折再满 M 减 D` vs `先满 M 减 D 再打 X 折`)
    let disc_re = Regex::new(r"(?:打|折上|会员|全单)\s*([一二三四五六七八九\d.]+\s*折)").unwrap();
    let every_full_re =
        Regex::new(r"每满\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?\s*(?:立)?减\s*(\d+(?:\.\d+)?)")
            .unwrap();
    let single_full_re = Regex::new(
        r"满\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?\s*(?:立)?减(?:免)?\s*(\d+(?:\.\d+)?)",
    )
    .unwrap();

    let disc_match = disc_re.captures(&body);
    let every_match = every_full_re.captures(&body);
    let single_match = if every_match.is_none() {
        single_full_re.captures(&body)
    } else {
        None
    };

    let apply_full_reduction = |cur: f64| -> Option<f64> {
        if let Some(em) = &every_match {
            let thr = em.get(1)?.as_str().parse::<f64>().ok()?;
            let off = em.get(2)?.as_str().parse::<f64>().ok()?;
            if thr > 0.0 {
                return Some(cur - (cur / thr).floor() * off);
            }
        } else if let Some(sm) = &single_match {
            let thr = sm.get(1)?.as_str().parse::<f64>().ok()?;
            let off = sm.get(2)?.as_str().parse::<f64>().ok()?;
            // STRICT check: only deduct `off` if `cur >= thr`!
            return Some(if cur >= thr { cur - off } else { cur });
        } else {
            // Unconditional tail reduction (`减免了 20 鲸币尾数`)
            let direct_cut_re =
                Regex::new(r"(?:减免了?|立减|优惠了?)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?")
                    .unwrap();
            if let Some(dc) = direct_cut_re.captures(&body) {
                let cut = dc.get(1)?.as_str().parse::<f64>().ok()?;
                return Some(cur - cut);
            }
        }
        Some(cur)
    };

    if let Some(dm) = disc_match {
        let rate = parse_discount_token(dm.get(1)?.as_str())?;
        let disc_pos = dm.get(0)?.start();
        let full_pos = every_match
            .as_ref()
            .or(single_match.as_ref())
            .and_then(|c| c.get(0))
            .map(|m| m.start());

        if let Some(fp) = full_pos {
            if fp < disc_pos && !body.contains("折后满") {
                total = apply_full_reduction(total)?;
                total *= rate;
            } else {
                total *= rate;
                total = apply_full_reduction(total)?;
            }
        } else {
            total *= rate;
            total = apply_full_reduction(total)?;
        }
    } else {
        total = apply_full_reduction(total)?;
    }

    // Percentage surcharge / tax (`附加 5%` / `加收 10%`) or flat surcharge (`加收 15`)
    let pct_add_re = Regex::new(r"(?:附加了?|加收)\s*(\d+(?:\.\d+)?)\s*%").unwrap();
    if let Some(pc) = pct_add_re.captures(&body) {
        let pct = pc.get(1)?.as_str().parse::<f64>().ok()?;
        total *= 1.0 + pct / 100.0;
    } else {
        let flat_add_re = Regex::new(r"加收\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)?").unwrap();
        if let Some(ac) = flat_add_re.captures(&body) {
            let add = ac.get(1)?.as_str().parse::<f64>().ok()?;
            total += add;
        }
    }

    total -= voucher_off;
    Some(format_number(total.max(0.0)))
}

// ============================================================================
// 6. solve_incl_excl: 2-Set & 3-Set Inclusion-Exclusion Principle
// ============================================================================

pub fn solve_incl_excl(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // 1. Three-set inclusion-exclusion (`三项都` / `三种都`)
    if body.contains("三项") || body.contains("三种") {
        if let Some(ans) = solve_three_sets(&body) {
            return Some(ans);
        }
    }

    // 2. Two-set inclusion-exclusion
    solve_two_sets(&body)
}

fn solve_three_sets(body: &str) -> Option<String> {
    let tot_re = Regex::new(r"(?:共有|有|共)\s*(\d+)\s*(?:名|位|个|人|家|户)").unwrap();
    let total = tot_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<i64>().ok())?;

    let before_pair = body.split("同时").next().unwrap_or(body);
    let single_re = Regex::new(
        r"(?:会|经营|参加|选修|订阅)[\u{4e00}-\u{9fff}A-Za-z]{1,8}?的有?\s*(\d+)\s*(?:人|名|家|户)",
    )
    .unwrap();
    let singles: Vec<i64> = single_re
        .captures_iter(before_pair)
        .filter_map(|c| c.get(1)?.as_str().parse::<i64>().ok())
        .collect();

    let pair_re = Regex::new(
        r"同时(?:会|经营|参加|选修|订阅)[\u{4e00}-\u{9fff}A-Za-z]{1,8}?(?:和|与)[\u{4e00}-\u{9fff}A-Za-z]{1,8}?的有?\s*(\d+)\s*(?:人|名|家|户)",
    )
    .unwrap();
    let pairs: Vec<i64> = pair_re
        .captures_iter(body)
        .filter_map(|c| c.get(1)?.as_str().parse::<i64>().ok())
        .collect();

    if singles.len() < 3 || pairs.len() < 3 {
        return None;
    }
    let s1: i64 = singles[..3].iter().sum();
    let s2: i64 = pairs[..3].iter().sum();

    let all3_re =
        Regex::new(r"三(?:项|种)[^0-9？?\n]{0,8}?都(?:会|经营|参加|选修|订阅)?的有?\s*(\d+)\s*人")
            .unwrap();
    let none3_re = Regex::new(
        r"三(?:项|种)[^0-9？?\n]{0,8}?都不(?:会|经营|参加|选修|订阅)?的有?\s*(\d+)\s*人",
    )
    .unwrap();

    let ask_clause = body
        .rsplit_once(['。', '；', '\n'])
        .map_or(body, |(_, tail)| tail);

    if let Some(c3) = all3_re.captures(body) {
        let s3 = c3.get(1)?.as_str().parse::<i64>().ok()?;
        let union = s1 - s2 + s3;
        let none = total - union;
        if none < 0 {
            return None;
        }
        if ask_clause.contains("都不") {
            return Some(none.to_string());
        }
        if ask_clause.contains("至少") {
            return Some(union.to_string());
        }
    } else if let Some(cn) = none3_re.captures(body) {
        let none = cn.get(1)?.as_str().parse::<i64>().ok()?;
        let union = total - none;
        let s3 = union - s1 + s2;
        if s3 >= 0 && (ask_clause.contains("三项都") || ask_clause.contains("三种都")) {
            return Some(s3.to_string());
        }
    }
    None
}

fn solve_two_sets(body: &str) -> Option<String> {
    let ask_clause = body
        .rsplit_once(['。', '；', '\n'])
        .map_or(body, |(_, tail)| tail);

    // Extract named sets A and B if possible:
    // Pattern 1: `18 人经营鲸木料，21 人经营船帆布`
    // Pattern 2: `会开车的有25人，会电脑的有30人` / `远航南洋的本地船长共有18人，...北上天津卫的本地船长共有12人`
    let set_re1 = Regex::new(
        r"(\d+)\s*(?:人|名|家|户)(?:经营|使用|会|参加|选修|去过|喜爱)([\u{4e00}-\u{9fff}A-Za-z]{1,8})",
    )
    .unwrap();
    // The name capture is non-greedy so `使用甲软件的有52人` yields `甲软件`,
    // not `甲软件的`; the optional `的...` group then consumes the linker.
    let set_re2 = Regex::new(
        r"(?:经营|使用|会|参加|选修|远航|北上|去过|喜爱)([\u{4e00}-\u{9fff}A-Za-z]{1,8}?)(?:的[^0-9，。\n]{0,8}?)?(?:共有|有)\s*(\d+)\s*(?:人|名|家|户)",
    )
    .unwrap();

    // Byte ranges of the `N 人` counts that belong to a *set*, not to the population.
    // `tot_re` below also matches `共有 N 人`, so without this a phrase such as
    // `…北上天津卫的本地船长共有12人` would be misread as "there are 12 people in total".
    let mut set_spans: Vec<(usize, usize)> = Vec::new();

    let mut sets: Vec<(String, i64)> = set_re1
        .captures_iter(body)
        .filter_map(|c| {
            let name = c.get(2)?.as_str().to_string();
            let count = c.get(1)?.as_str().parse::<i64>().ok()?;
            set_spans.push((c.get(1)?.start(), c.get(0)?.end()));
            Some((name, count))
        })
        .collect();
    if sets.len() < 2 {
        sets.clear();
        set_spans.clear();
        sets = set_re2
            .captures_iter(body)
            .filter_map(|c| {
                let name = c.get(1)?.as_str().to_string();
                let count = c.get(2)?.as_str().parse::<i64>().ok()?;
                set_spans.push((c.get(2)?.start(), c.get(0)?.end()));
                Some((name, count))
            })
            .collect();
    }
    if sets.len() < 2 {
        return None;
    }

    let (name_a, mut count_a) = sets[0].clone();
    let (name_b, mut count_b) = sets[1].clone();

    // Handle clerical exclusion note (`南洋名录中误将一位...列入（他从未去过天津卫）...应将其剔除`)
    if body.contains("误将一位") && body.contains("剔除") {
        let wrong_pos = body.find("误将一位").unwrap_or(0);
        // Look back up to 24 *characters*, not bytes: the surrounding prompt can mix
        // ASCII and CJK text, so `wrong_pos - 24` may land inside a UTF-8 code point.
        let prefix_start = body[..wrong_pos]
            .char_indices()
            .rev()
            .nth(23)
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        let prefix = &body[prefix_start..wrong_pos];
        if prefix.contains(&name_b) {
            count_b -= 1;
        } else {
            count_a -= 1;
        }
    }

    // Total population (optional when asking union from |A|, |B|, |A∩B|)
    // Survey-style prompts phrase the population as `共访问了80名用户` or
    // `调查了 80 人` rather than `共有 80 人`.
    let tot_re = Regex::new(
        r"(?:商会有|共有|单位有|班有|全班|总共有?|访问了?|调查了?|统计了?|采访了?|询问了?)\s*(\d+)\s*(?:名|位|个|人|家|户)",
    )
    .unwrap();
    // First `N 人` that is *not* already owned by a set match: the earliest such
    // match is the population clause, later ones are the per-set counts.
    let total = tot_re
        .captures_iter(body)
        .find(|c| match c.get(0) {
            Some(m) => !set_spans.iter().any(|&(s, e)| s < m.end() && m.start() < e),
            None => false,
        })
        .and_then(|c| c.get(1)?.as_str().parse::<i64>().ok());

    // Neither (`还有 N 人既不...` / `两样都不会的有 N 人` / `都不经营的有 N 人`)
    let neither_re1 =
        Regex::new(r"(\d+)\s*(?:人|名|家|户)(?:既不|两样都不|两种都不|都不)").unwrap();
    let neither_re2 = Regex::new(
        r"(?:既不[^0-9？?\n]{1,20}|两样都不[\u{4e00}-\u{9fff}]{0,4}|两种都不[\u{4e00}-\u{9fff}]{0,4}|都不[\u{4e00}-\u{9fff}]{1,6})的有?\s*(\d+)\s*(?:人|名|家|户)",
    )
    .unwrap();
    let given_neither = neither_re1
        .captures(body)
        .or_else(|| neither_re2.captures(body))
        .and_then(|c| c.get(1)?.as_str().parse::<i64>().ok());

    // Both (`有 N 人既...也/又...` / `同时经营...的有 N 人` / `两样都会的有 N 人`)
    let both_re1 =
        Regex::new(r"(\d+)\s*(?:人|名|家|户)(?:既[\u{4e00}-\u{9fff}]{1,12}?(?:也|又)|同时)")
            .unwrap();
    let both_re2 = Regex::new(
        r"(?:同时[\u{4e00}-\u{9fff}和与]{2,16}|两样都[\u{4e00}-\u{9fff}]{1,4}|两种都[\u{4e00}-\u{9fff}]{1,4})的有?\s*(\d+)\s*(?:人|名|家|户)",
    )
    .unwrap();
    let given_both = both_re1
        .captures(body)
        .or_else(|| both_re2.captures(body))
        .and_then(|c| c.get(1)?.as_str().parse::<i64>().ok());

    let (both, union, neither_opt) = match (total, given_neither, given_both) {
        (Some(tot), Some(nei), _) => {
            let u = tot - nei;
            let b = count_a + count_b - u;
            (b, u, Some(nei))
        }
        (tot_opt, _, Some(b)) => {
            let u = count_a + count_b - b;
            let nei = tot_opt.map(|t| t - u);
            (b, u, nei)
        }
        (Some(tot), None, None) if body.contains("每人至少") || body.contains("人人至少") =>
        {
            let u = tot;
            let b = count_a + count_b - u;
            (b, u, Some(0))
        }
        _ => return None,
    };

    if both < 0 || both > count_a.min(count_b) || union < count_a.max(count_b) {
        return None;
    }
    if let Some(nei) = neither_opt {
        if nei < 0 {
            return None;
        }
    }

    // Determine which quantity the question asks for!
    // 1) `只经营 A 而不经营 B` / `只会 A 不会 B` / `仅经营 A`
    if ask_clause.contains("只") || ask_clause.contains("仅") {
        if ask_clause.contains("一种") || ask_clause.contains("一项") || ask_clause.contains("一样")
        {
            return Some(((count_a - both) + (count_b - both)).to_string());
        }
        let not_pos = ask_clause
            .find("不")
            .or_else(|| ask_clause.find("未"))
            .unwrap_or(ask_clause.len());
        let only_part = &ask_clause[..not_pos];
        if !name_a.is_empty() && only_part.contains(&name_a) && !only_part.contains(&name_b) {
            return Some((count_a - both).to_string());
        }
        if !name_b.is_empty() && only_part.contains(&name_b) && !only_part.contains(&name_a) {
            return Some((count_b - both).to_string());
        }
    }

    // 2) `恰有一种` / `恰好经营一种`
    if ask_clause.contains("恰有") || ask_clause.contains("恰好") {
        if ask_clause.contains("一") {
            return Some(((count_a - both) + (count_b - both)).to_string());
        }
    }

    // 3) `都不` (`既不...也不` / `两样都不会` / `都不经营`)
    if ask_clause.contains("都不") || ask_clause.contains("既不") {
        return neither_opt.map(|n| n.to_string());
    }

    // 4) `至少` (`至少一种` / `至少经营其中一种` / `至少一地` / `至少会一样`)
    if ask_clause.contains("至少") {
        return Some(union.to_string());
    }

    // 5) `同时` / `都` (`同时经营` / `两样都会` / `都去过`)
    if ask_clause.contains("同时") || ask_clause.contains("都") || ask_clause.contains("兼") {
        return Some(both.to_string());
    }

    None
}

// ============================================================================
// 10. solve_reverse: Backward Induction (Multiplier/Add-Sub, Halving, Algae, Tiered Price)
// ============================================================================

pub fn solve_reverse(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // Subfamily A: Exponential growth reverse (`晶盐藻` / `荷花` / `变为前一天的 M 倍` / `翻一倍`)
    if body.contains("铺满") && (body.contains("倍") || body.contains("翻")) {
        let day_re = Regex::new(r"第\s*(\d+)\s*(?:天|小时|分钟)[^。\n]{0,8}?铺满").unwrap();
        let mult_re = Regex::new(r"变为前一天(?:的)?\s*(\d+)\s*倍").unwrap();
        let frac_re = Regex::new(r"([一二两三四五六七八九十\d]+)分之一").unwrap();
        let full_day = day_re
            .captures(&body)
            .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok());
        let mult = if body.contains("翻一倍") || body.contains("翻倍") {
            Some(2u64)
        } else {
            mult_re
                .captures(&body)
                .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())
        };
        let denom = if body.contains("一半") {
            Some(2u64)
        } else {
            frac_re
                .captures(&body)
                .and_then(|c| parse_cn_or_int(c.get(1)?.as_str()))
        };

        if let (Some(day), Some(m), Some(den)) = (full_day, mult, denom) {
            if m > 1 && den > 1 {
                let mut p = 1u64;
                let mut steps = 0u64;
                while p < den && steps < 60 {
                    p = p.saturating_mul(m);
                    steps += 1;
                }
                if p == den && day >= steps {
                    return Some((day - steps).to_string());
                }
            }
        }
    }

    // Subfamily B: Iterative `每次翻倍/变为 M 倍，再吃/卖/喝/送/花掉 D (或加 D)，经过 K 次剩 R`
    if body.contains("最初")
        || body.contains("原来有")
        || body.contains("原有")
        || body.contains("起初")
    {
        if let Some(ans) = solve_iterative_reverse(&body) {
            return Some(ans);
        }
    }

    // Subfamily C: Tiered discount + surcharge + subsidy reverse (`最终实际支付了...原价总额是多少`)
    if (body.contains("原价总额") || body.contains("原价是多少"))
        && (body.contains("实际支付") || body.contains("最终支付"))
        && body.contains("折")
    {
        if let Some(ans) = solve_tiered_price_reverse(&body) {
            return Some(ans);
        }
    }

    None
}

fn solve_iterative_reverse(body: &str) -> Option<String> {
    // 1. Halving ("吃掉一半多/零 D 个" or "卖出一半少 D 个")
    if body.contains("一半") {
        let more_re =
            Regex::new(r"一半(?:又|再)?(?:多(?:吃|卖|拿|用|送)?|零)\s*([一二两三四五六七八九十\d]+)\s*[个只份件枚斤]")
                .unwrap();
        let less_re = Regex::new(
            r"一半(?:少(?:吃|卖|拿|用|送)?|还差)\s*([一二两三四五六七八九十\d]+)\s*[个只份件枚斤]",
        )
        .unwrap();

        let delta: i64 = if let Some(c) = more_re.captures(body) {
            // Remaining = x/2 - d  =>  x = (rem + d) * 2
            parse_cn_or_int(c.get(1)?.as_str())? as i64
        } else if let Some(c) = less_re.captures(body) {
            // Remaining = x/2 + d  =>  x = (rem - d) * 2
            -(parse_cn_or_int(c.get(1)?.as_str())? as i64)
        } else {
            0
        };

        let morning_re =
            Regex::new(r"第\s*([一二两三四五六七八九十\d]+)\s*天(?:早上|清晨|还没吃)").unwrap();
        let steps_re =
            Regex::new(r"(?:经过|连续|一共|共)?\s*([一二两三四五六七八九十\d]+)\s*(?:次|天|道|轮)")
                .unwrap();
        let rem_re = Regex::new(
            r"(?:只剩|还剩|剩下|剩余|剩)\s*([一二两三四五六七八九十\d]+)\s*[个只份件枚斤]?",
        )
        .unwrap();

        let steps = if let Some(mc) = morning_re.captures(body) {
            parse_cn_or_int(mc.get(1)?.as_str())?.saturating_sub(1)
        } else {
            steps_re
                .captures(body)
                .and_then(|c| parse_cn_or_int(c.get(1)?.as_str()))?
        };
        let mut cur = rem_re
            .captures(body)
            .and_then(|c| parse_cn_or_int(c.get(1)?.as_str()))? as i64;
        if steps == 0 || steps > 40 {
            return None;
        }
        for _ in 0..steps {
            cur = (cur + delta) * 2;
            if cur < 0 {
                return None;
            }
        }
        return Some(cur.to_string());
    }

    // 2. Multiplying ("每次翻倍/变为 M 倍，再吃/喝/卖/送/付 D 个，经过 K 次后还剩/恰好用完 R")
    let mult: i64 = if body.contains("翻倍") || body.contains("翻一倍") || body.contains("加倍")
    {
        2
    } else {
        let m_re =
            Regex::new(r"(?:变为原来的?|乘以?)\s*([一二两三四五六七八九十\d]+)\s*倍?").unwrap();
        m_re.captures(body)
            .and_then(|c| parse_cn_or_int(c.get(1)?.as_str()))? as i64
    };
    if mult <= 1 {
        return None;
    }

    let sub_re = Regex::new(
        r"(?:再)?(?:吃掉?|喝掉?|卖出?|送出?|拿走|花掉?|付|交纳?|扣去?)\s*([一二两三四五六七八九十\d]+)\s*[个只份件枚斗壶文鲸金币元]?",
    )
    .unwrap();
    let add_re = Regex::new(
        r"(?:再)?(?:加上|增加|获赠|添上|补入)\s*([一二两三四五六七八九十\d]+)\s*[个只份件枚斗壶文鲸金币元]?",
    )
    .unwrap();

    // Forward: next = cur * mult + signed_add
    let signed_add: i64 = if let Some(c) = sub_re.captures(body) {
        -(parse_cn_or_int(c.get(1)?.as_str())? as i64)
    } else if let Some(c) = add_re.captures(body) {
        parse_cn_or_int(c.get(1)?.as_str())? as i64
    } else {
        return None;
    };

    let steps_re = Regex::new(
        r"(?:经过|连过|连续|共遇|一共|经过了)\s*([一二两三四五六七八九十\d]+)\s*(?:次|天|道|家|处|店|花|轮)",
    )
    .unwrap();
    let steps = steps_re
        .captures(body)
        .and_then(|c| parse_cn_or_int(c.get(1)?.as_str()))?;
    if steps == 0 || steps > 40 {
        return None;
    }

    let rem: i64 = if body.contains("喝光")
        || body.contains("用完")
        || body.contains("一滴不剩")
        || body.contains("分文不剩")
    {
        0
    } else {
        let rem_re =
            Regex::new(r"(?:只剩|还剩|剩下|剩余|剩)\s*([一二两三四五六七八九十\d]+)").unwrap();
        rem_re
            .captures(body)
            .and_then(|c| parse_cn_or_int(c.get(1)?.as_str()))? as i64
    };

    // Inverse: prev = (cur - signed_add) / mult
    let mut num = rem;
    let mut den = 1i64;
    // Use exact rational arithmetic so fractional initial values (like Li Bai's 7/8 dou of wine) or integers both work!
    for _ in 0..steps {
        num -= signed_add * den;
        den *= mult;
        let g = gcd(num.unsigned_abs(), den.unsigned_abs()) as i64;
        if g > 1 {
            num /= g;
            den /= g;
        }
    }
    if num < 0 {
        return None;
    }
    if den == 1 {
        Some(num.to_string())
    } else {
        Some(format_number((num as f64) / (den as f64)))
    }
}

fn solve_tiered_price_reverse(body: &str) -> Option<String> {
    let thr_re = Regex::new(r"(\d+)\s*(?:鲸币|金币|元)?\s*(?:以内|以下)").unwrap();
    let thr = thr_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())?;

    let disc_re = Regex::new(r"([一二三四五六七八九\d.]+\s*折)").unwrap();
    let discounts: Vec<f64> = disc_re
        .captures_iter(body)
        .filter_map(|c| parse_discount_token(c.get(1)?.as_str()))
        .collect();
    if discounts.is_empty() {
        return None;
    }
    let d_in = discounts[0];
    let d_out = *discounts.get(1).unwrap_or(&d_in);

    let rate_re = Regex::new(r"(?:加收|增收|收取)\s*(\d+(?:\.\d+)?)\s*%").unwrap();
    let rate = rate_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .map_or(1.0, |p| 1.0 + p / 100.0);

    let sub_re =
        Regex::new(r"(?:减去|减免|抵扣|返现)[^0-9\n]{0,14}?(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)")
            .unwrap();
    let sub = sub_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .unwrap_or(0.0);

    let target_re =
        Regex::new(r"(?:支付了?|实付了?)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)").unwrap();
    let target = target_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())?;

    let forward = |x: f64| -> f64 {
        let base = if x <= thr {
            x * d_in
        } else {
            thr * d_in + (x - thr) * d_out
        };
        base * rate - sub
    };

    let x1 = (target + sub) / (rate * d_in);
    if x1 > 0.0 && x1 <= thr && (forward(x1.round()) - target).abs() < 1e-6 {
        return Some(format!("{}", x1.round() as i64));
    }
    let x2 = thr + ((target + sub) / rate - thr * d_in) / d_out;
    if x2 > thr && (forward(x2.round()) - target).abs() < 1e-6 {
        return Some(format!("{}", x2.round() as i64));
    }
    None
}

// ============================================================================
// 11. solve_tiered_fee: Tiered Storage, Port Rules, Step Fees & Progressive Brackets
// ============================================================================

pub fn solve_tiered_fee(prompt: &str) -> Option<String> {
    let body = strip_exam_header(prompt);

    // 1. WhaleTown Warehouse Tiered Storage (`阶梯仓储规章`)
    if body.contains("阶梯仓储规章") || (body.contains("免费寄存") && body.contains("仓储费"))
    {
        if let Some(ans) = solve_warehouse_storage_tier(&body) {
            return Some(ans);
        }
    }

    // 2. WhaleTown Port Berth / Entry Rules (`入港规章` / `停泊费` / `入港费`)
    if body.contains("停泊费")
        || body.contains("入港规章")
        || (body.contains("入港费") && body.contains("基础"))
    {
        if let Some(ans) = solve_port_fee(&body) {
            return Some(ans);
        }
    }

    // 3. First-unit + step ceiling fee (Parking `首小时`, Express `首重`, Teleport `起步价`)
    if let Some(ans) = solve_step_ceiling_fee(&body) {
        return Some(ans);
    }

    // 4. Multi-bracket progressive purchase / clearance / electricity pricing
    if let Some(ans) = solve_progressive_brackets(&body) {
        return Some(ans);
    }

    None
}

fn solve_warehouse_storage_tier(body: &str) -> Option<String> {
    let free_re = Regex::new(r"前\s*(\d+)\s*天[^；。\n]*免费").unwrap();
    let mid_re = Regex::new(r"第\s*(\d+)\s*天至第\s*(\d+)\s*天[^；。\n]*每天收费\s*(\d+)").unwrap();
    let top_re = Regex::new(r"第\s*(\d+)\s*天起每天收费\s*(\d+)").unwrap();
    let stay_re = Regex::new(r"共\s*(\d+)\s*天").unwrap();

    let free_days = free_re
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<u64>()
        .ok()?;
    let mc = mid_re.captures(body)?;
    let mid_start = mc.get(1)?.as_str().parse::<u64>().ok()?;
    let mid_end = mc.get(2)?.as_str().parse::<u64>().ok()?;
    let mid_rate = mc.get(3)?.as_str().parse::<u64>().ok()?;
    let tc = top_re.captures(body)?;
    let top_start = tc.get(1)?.as_str().parse::<u64>().ok()?;
    let top_rate = tc.get(2)?.as_str().parse::<u64>().ok()?;
    let total_days = stay_re
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<u64>()
        .ok()?;

    let mut fee = 0u64;
    for d in 1..=total_days {
        if d <= free_days {
            continue;
        } else if d >= mid_start && d <= mid_end {
            fee += mid_rate;
        } else if d >= top_start {
            fee += top_rate;
        }
    }
    Some(fee.to_string())
}

fn solve_port_fee(body: &str) -> Option<String> {
    let base_re =
        Regex::new(r"基础(?:停泊费|入港费|泊位费)?\s*(?:为)?\s*(\d+)\s*(?:鲸币|金币)").unwrap();
    let base = base_re
        .captures(body)?
        .get(1)?
        .as_str()
        .parse::<f64>()
        .ok()?;

    let over_re = Regex::new(
        r"(严格超过|严格大于|达到或超过|超过|大于)\s*(\d+)\s*(?:单位)?[^。；\n]{0,20}?(?:加收)?(?:超重费)?\s*(\d+)",
    )
    .unwrap();
    let load_re = Regex::new(r"(?:运载|货重)\s*(\d+(?:\.\d+)?)\s*单位").unwrap();
    let load = load_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())?;

    let mut fee = base;
    let mut is_overweight = false;
    if let Some(oc) = over_re.captures(body) {
        let strict = !oc.get(1)?.as_str().contains("达到或超过");
        let lim = oc.get(2)?.as_str().parse::<f64>().ok()?;
        let add = oc.get(3)?.as_str().parse::<f64>().ok()?;
        is_overweight = if strict { load > lim } else { load >= lim };
        if is_overweight {
            fee += add;
        }
    }

    // Night scheduling surcharge
    let night_re = Regex::new(r"夜间(?:入港)?加收夜间调度费\s*(\d+)").unwrap();
    let night_fee = night_re
        .captures(body)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .unwrap_or(0.0);
    let is_night = (body.contains("夜间入港") || body.contains("于夜间"))
        && !body.contains("白天入港")
        && !body.contains("于白天");
    let is_mercy = body.contains("急难补给船") && !body.contains("不属于急难补给船");
    if night_fee > 0.0 && is_night && !is_mercy {
        fee += night_fee;
    }

    // Gold card vs guild half-price
    let has_card =
        (body.contains("持有商会金卡") || body.contains("持商会金卡") || body.contains("持有金卡"))
            && !body.contains("未持有")
            && !body.contains("不持有");
    let cut_re = Regex::new(r"金卡[^。；\n]{0,12}?减免\s*(\d+)").unwrap();
    if has_card {
        if let Some(cc) = cut_re.captures(body) {
            fee -= cc.get(1)?.as_str().parse::<f64>().ok()?;
        }
    } else if body.contains("是公会成员") && !body.contains("不是公会成员") {
        // Only apply relief when the question explicitly states the amount;
        // guessing `base * 0.5` silently invents a discount on unrelated prompts.
        let half_re = Regex::new(r"半价减免[（(]即减\s*(\d+(?:\.\d+)?)\s*元?[）)]").unwrap();
        if let Some(relief) = half_re
            .captures(body)
            .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        {
            let cancel_guild = body.contains("取消公会减免") && is_overweight && is_night;
            if !cancel_guild {
                fee -= relief;
            }
        }
    }

    Some(format_number(fee.max(0.0)))
}

fn solve_step_ceiling_fee(body: &str) -> Option<String> {
    // 1. Parking fee (`首小时收费 F 元，超过 1 小时后每半小时收费 P 元...停车 H 小时 M 分钟`)
    if body.contains("停车") && body.contains("首小时") {
        let first_re = Regex::new(r"首小时收费\s*(\d+(?:\.\d+)?)").unwrap();
        let half_re = Regex::new(r"每半小时(?:收费|加收)\s*(\d+(?:\.\d+)?)").unwrap();
        let dur_re =
            Regex::new(r"停车\s*(\d+(?:\.\d+)?)\s*小时(?:\s*(\d+(?:\.\d+)?)\s*分(?:钟)?)?")
                .unwrap();
        if let (Some(fc), Some(hc)) = (first_re.captures(body), half_re.captures(body)) {
            let tail = &body[hc.get(0)?.end()..];
            if let Some(dc) = dur_re.captures_iter(tail).last() {
                let first = fc.get(1)?.as_str().parse::<f64>().ok()?;
                let per_half = hc.get(1)?.as_str().parse::<f64>().ok()?;
                let hrs = dc.get(1)?.as_str().parse::<f64>().ok()?;
                let mins = dc
                    .get(2)
                    .and_then(|m| m.as_str().parse::<f64>().ok())
                    .unwrap_or(0.0);
                let total_mins = hrs * 60.0 + mins;
                let extra = (total_mins - 60.0).max(0.0);
                let cost = first + (extra / 30.0).ceil() * per_half;
                return Some(format_number(cost));
            }
        }
    }

    // 2. Express shipping (`首重 B 千克以内收费 F 元，超过部分每增加 S 千克加收 P 元...重 W 千克`)
    // NOTE: Must search AFTER `step_re` so `"首重1千克"` / `"续重1千克"` never shadows `"重4.2千克"`!
    if body.contains("首重") {
        let base_re = Regex::new(
            r"首重\s*(\d+(?:\.\d+)?)\s*(?:千克|公斤)[^0-9\n]{0,10}?(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)",
        )
        .unwrap();
        let step_re = Regex::new(
            r"每(?:增加|续重)?\s*(\d+(?:\.\d+)?)\s*(?:千克|公斤)(?:加收|收费)\s*(\d+(?:\.\d+)?)",
        )
        .unwrap();
        let w_re =
            Regex::new(r"(?:包裹|货物|快件|邮件|重|重量(?:为)?)\s*(\d+(?:\.\d+)?)\s*(?:千克|公斤)")
                .unwrap();
        if let (Some(bc), Some(sc)) = (base_re.captures(body), step_re.captures(body)) {
            let tail = &body[sc.get(0)?.end()..];
            if let Some(wc) = w_re.captures_iter(tail).last() {
                let base_kg = bc.get(1)?.as_str().parse::<f64>().ok()?;
                let first_fee = bc.get(2)?.as_str().parse::<f64>().ok()?;
                let step_kg = sc.get(1)?.as_str().parse::<f64>().ok()?;
                let step_fee = sc.get(2)?.as_str().parse::<f64>().ok()?;
                let w = wc.get(1)?.as_str().parse::<f64>().ok()?;
                if step_kg > 0.0 {
                    let extra = (w - base_kg).max(0.0);
                    let cost = first_fee + (extra / step_kg).ceil() * step_fee;
                    return Some(format_number(cost));
                }
            }
        }
    }

    // 3. Distance起步价 (`起步价 F（包含/含 B 公里），超过 B 公里后每公里加收 R...距离 D 公里`)
    if body.contains("起步价") && body.contains("公里") {
        let base_re = Regex::new(
            r"起步价(?:为)?\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)[^0-9\n]{0,10}?(?:包含|含|内)\s*(\d+(?:\.\d+)?)\s*公里",
        )
        .unwrap();
        let step_re =
            Regex::new(r"每公里(?:加收|收费)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)").unwrap();
        let dist_re =
            Regex::new(r"(?:距离|行驶了?|传送距离|路程(?:为)?|全程|乘车)\s*(\d+(?:\.\d+)?)\s*公里")
                .unwrap();
        if let (Some(bc), Some(sc)) = (base_re.captures(body), step_re.captures(body)) {
            let tail = &body[sc.get(0)?.end()..];
            if let Some(dc) = dist_re.captures_iter(tail).last() {
                let first_fee = bc.get(1)?.as_str().parse::<f64>().ok()?;
                let base_km = bc.get(2)?.as_str().parse::<f64>().ok()?;
                let per_km = sc.get(1)?.as_str().parse::<f64>().ok()?;
                let dist = dc.get(1)?.as_str().parse::<f64>().ok()?;
                let extra = (dist - base_km).max(0.0).ceil();
                return Some(format_number(first_fee + extra * per_km));
            }
        }
    }

    None
}

fn solve_progressive_brackets(body: &str) -> Option<String> {
    // A. Clearance sulfur tier (`基础清关费每吨20金币；若单批申报量超过50吨...每吨减免5金币...某商队报关80吨`)
    if body.contains("清关费") {
        let unit_re = Regex::new(r"基础清关费每吨\s*(\d+(?:\.\d+)?)").unwrap();
        let lim_re = Regex::new(r"超过\s*(\d+(?:\.\d+)?)\s*吨").unwrap();
        let disc_re = Regex::new(r"每吨减免\s*(\d+(?:\.\d+)?)").unwrap();
        let qty_re =
            Regex::new(r"(?:报关了?|实际申报了?|共申报了?)\s*(\d+(?:\.\d+)?)\s*吨").unwrap();
        if let (Some(uc), Some(lc), Some(dc), Some(qc)) = (
            unit_re.captures(body),
            lim_re.captures(body),
            disc_re.captures(body),
            qty_re.captures(body),
        ) {
            let unit = uc.get(1)?.as_str().parse::<f64>().ok()?;
            let lim = lc.get(1)?.as_str().parse::<f64>().ok()?;
            let disc = dc.get(1)?.as_str().parse::<f64>().ok()?;
            let tons = qc.get(1)?.as_str().parse::<f64>().ok()?;
            let case_tail = body.rsplit("报关").next().unwrap_or(body);
            let is_bad = case_tail.contains("超标")
                && !case_tail.contains("未超标")
                && !case_tail.contains("不超标");
            if is_bad {
                let alt_re = Regex::new(r"按每吨\s*(\d+(?:\.\d+)?)").unwrap();
                let alt = alt_re
                    .captures(body)
                    .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
                    .unwrap_or(unit);
                return Some(format_number(tons * alt));
            }
            let cost = tons.min(lim) * unit + (tons - lim).max(0.0) * (unit - disc);
            return Some(format_number(cost));
        }
    }

    // B. Tiered electricity bill -> solve kWh (`阶梯电价...电费总计 E 元`)
    if body.contains("电费总计") && body.contains("每度") {
        let tot_re = Regex::new(r"电费总计\s*(\d+(?:\.\d+)?)\s*元").unwrap();
        let m1_re =
            Regex::new(r"(\d+)\s*度以内[^0-9\n]{0,12}?每度\s*(\d+(?:\.\d+)?)\s*元").unwrap();
        let m2_re =
            Regex::new(r"(\d+)\s*至\s*(\d+)\s*度[^0-9\n]{0,12}?每度\s*(\d+(?:\.\d+)?)\s*元")
                .unwrap();
        let m3_re =
            Regex::new(r"(\d+)\s*度以上[^0-9\n]{0,12}?每度\s*(\d+(?:\.\d+)?)\s*元").unwrap();
        if let (Some(tc), Some(c1), Some(c2), Some(c3)) = (
            tot_re.captures(body),
            m1_re.captures(body),
            m2_re.captures(body),
            m3_re.captures(body),
        ) {
            let total = tc.get(1)?.as_str().parse::<f64>().ok()?;
            let t1 = c1.get(1)?.as_str().parse::<f64>().ok()?;
            let p1 = c1.get(2)?.as_str().parse::<f64>().ok()?;
            let t2 = c2.get(2)?.as_str().parse::<f64>().ok()?;
            let p2 = c2.get(3)?.as_str().parse::<f64>().ok()?;
            let p3 = c3.get(2)?.as_str().parse::<f64>().ok()?;
            let b1 = t1 * p1;
            if total <= b1 {
                return Some(format_number(total / p1));
            }
            let b2 = (t2 - t1) * p2;
            if total <= b1 + b2 {
                return Some(format_number(t1 + (total - b1) / p2));
            }
            return Some(format_number(t2 + (total - b1 - b2) / p3));
        }
    }

    // C. 3-tier progressive commodity discount (`T1以内按原价/不打折；T1到/至T2部分打D2折；超过T2部分打D3折`)
    let unit_re =
        Regex::new(r"(?:原价|单价)\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)(?:/[吨个件箱斤])?")
            .unwrap();
    let t1_re = Regex::new(r"(\d+(?:\.\d+)?)\s*[吨个件箱斤]以内").unwrap();
    let t2_re = Regex::new(
        r"(\d+(?:\.\d+)?)\s*(?:[吨个件箱斤]?(?:到|至))\s*(\d+(?:\.\d+)?)\s*[吨个件箱斤]部分[^；。\n]{0,12}?打\s*([一二三四五六七八九\d.]+\s*折)",
    )
    .unwrap();
    let t3_re = Regex::new(
        r"超过\s*(\d+(?:\.\d+)?)\s*[吨个件箱斤]的部分打\s*([一二三四五六七八九\d.]+\s*折)",
    )
    .unwrap();
    let qty_re = Regex::new(r"(?:采购了?|订购了?)\s*(\d+(?:\.\d+)?)\s*[吨个件箱斤]").unwrap();

    if let (Some(uc), Some(c1), Some(c2), Some(qc)) = (
        unit_re.captures(body),
        t1_re.captures(body),
        t2_re.captures(body),
        qty_re.captures(body),
    ) {
        let price = uc.get(1)?.as_str().parse::<f64>().ok()?;
        let t1 = c1.get(1)?.as_str().parse::<f64>().ok()?;
        let t2 = c2.get(2)?.as_str().parse::<f64>().ok()?;
        let d2 = parse_discount_token(c2.get(3)?.as_str())?;
        let d3 = t3_re
            .captures(body)
            .and_then(|c| parse_discount_token(c.get(2)?.as_str()))
            .unwrap_or(d2);
        let qty = qc.get(1)?.as_str().parse::<f64>().ok()?;
        let extra_fee_re =
            Regex::new(r"额外支付[^0-9\n]{0,12}?(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)").unwrap();
        let extra_fee = extra_fee_re
            .captures(body)
            .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
            .unwrap_or(0.0);

        let mut v = qty.min(t1) * price;
        if qty > t1 {
            v += (qty.min(t2) - t1) * price * d2;
        }
        if qty > t2 {
            v += (qty - t2) * price * d3;
        }
        return Some(format_number(v + extra_fee));
    }

    // D. 2-tier bulk excess discount (`每斤 P 金币，满 T 斤以上部分打 D 折，采购了 Q 斤`)
    let b2_p = Regex::new(r"每[斤吨件箱个]\s*(\d+(?:\.\d+)?)\s*(?:鲸币|金币|元)").unwrap();
    let b2_t = Regex::new(
        r"满\s*(\d+(?:\.\d+)?)\s*[斤吨件箱个]以上(?:部分)?[^。；\n]{0,10}?打\s*([一二三四五六七八九\d.]+\s*折)",
    )
    .unwrap();
    let b2_q = Regex::new(r"(?:采购了?|购买了?)\s*(\d+(?:\.\d+)?)\s*[斤吨件箱个]").unwrap();
    if let (Some(pc), Some(tc), Some(qc)) = (
        b2_p.captures(body),
        b2_t.captures(body),
        b2_q.captures(body),
    ) {
        let price = pc.get(1)?.as_str().parse::<f64>().ok()?;
        let thr = tc.get(1)?.as_str().parse::<f64>().ok()?;
        let rate = parse_discount_token(tc.get(2)?.as_str())?;
        let qty = qc.get(1)?.as_str().parse::<f64>().ok()?;
        let total = qty.min(thr) * price + (qty - thr).max(0.0) * price * rate;
        return Some(format_number(total));
    }

    None
}

// ============================================================================
// High-Precision Bonus Math Solvers for Live WhaleTown Corpus
// ============================================================================

pub fn solve_extra_math(prompt: &str) -> Option<(String, &'static str)> {
    let body = strip_exam_header(prompt);

    // 1. Sum-Difference pair (`一套 A 和 B 打包总价共 T 鲸币，已知 A 比 B 贵 D 鲸币`)
    if body.contains("打包总价") && body.contains("贵") {
        let tot_re = Regex::new(r"总价共?\s*(\d+)\s*(?:鲸币|金币|元)").unwrap();
        let cmp_re =
            Regex::new(r"已知([\u{4e00}-\u{9fff}]{1,6})比([\u{4e00}-\u{9fff}]{1,6})贵\s*(\d+)")
                .unwrap();
        let ask_re = Regex::new(r"单买一件([\u{4e00}-\u{9fff}]{1,6})").unwrap();
        if let (Some(tc), Some(cc), Some(ac)) = (
            tot_re.captures(&body),
            cmp_re.captures(&body),
            ask_re.captures(&body),
        ) {
            let tot = tc.get(1)?.as_str().parse::<i64>().ok()?;
            let dear = cc.get(1)?.as_str();
            let cheap = cc.get(2)?.as_str();
            let diff = cc.get(3)?.as_str().parse::<i64>().ok()?;
            let target = ac.get(1)?.as_str();
            if (tot - diff) >= 0 && (tot - diff) % 2 == 0 {
                let cheap_val = (tot - diff) / 2;
                if target == cheap {
                    return Some((cheap_val.to_string(), "sum_diff"));
                } else if target == dear {
                    return Some(((cheap_val + diff).to_string(), "sum_diff"));
                }
            }
        }
    }

    // 2. Wood sawing (`锯成 N 段共耗时 T 分钟...锯成 M 段需要/共需多少分钟`)
    if body.contains("锯成") && body.contains("段") {
        let s1_re = Regex::new(r"锯成\s*(\d+)\s*段[^0-9\n]{0,6}?耗时\s*(\d+)\s*分钟").unwrap();
        let s2_re = Regex::new(r"锯成\s*(\d+)\s*段").unwrap();
        if let Some(c1) = s1_re.captures(&body) {
            let after_s1 = &body[c1.get(0)?.end()..];
            if let Some(c2) = s2_re.captures(after_s1) {
                let n1 = c1.get(1)?.as_str().parse::<u64>().ok()?;
                let t1 = c1.get(2)?.as_str().parse::<f64>().ok()?;
                let n2 = c2.get(1)?.as_str().parse::<u64>().ok()?;
                if n1 > 1 && n2 >= 1 {
                    let ans = t1 * ((n2 - 1) as f64) / ((n1 - 1) as f64);
                    return Some((format_number(ans), "wood_sawing"));
                }
            }
        }
    }

    // 3. Harmonic round-trip average speed (`单趟距离为 D 海里...去程逆风时速 V1...返程顺风时速 V2...平均时速`)
    if body.contains("往返")
        && body.contains("去程")
        && body.contains("返程")
        && body.contains("时速")
    {
        let v1_re = Regex::new(r"去程[^0-9\n]{0,10}?时速为?\s*(\d+(?:\.\d+)?)").unwrap();
        let v2_re = Regex::new(r"返程[^0-9\n]{0,10}?时速为?\s*(\d+(?:\.\d+)?)").unwrap();
        if body.contains("平均时速") || body.contains("平均速度") {
            if let (Some(c1), Some(c2)) = (v1_re.captures(&body), v2_re.captures(&body)) {
                let v1 = c1.get(1)?.as_str().parse::<f64>().ok()?;
                let v2 = c2.get(1)?.as_str().parse::<f64>().ok()?;
                if v1 + v2 > 0.0 {
                    let avg = 2.0 * v1 * v2 / (v1 + v2);
                    return Some((format_number(avg), "harmonic_speed"));
                }
            }
        }
    }

    // 4. Voyage total minutes (`去程航行用了 H1 小时 M1 分钟，装卸...耗时 M2 分钟，返程...用了 H3 小时 M3 分钟`)
    if body.contains("去程航行用了") && body.contains("装卸") && body.contains("分钟") {
        let hm_re = Regex::new(r"(\d+)\s*小时\s*(\d+)\s*分钟").unwrap();
        let load_re = Regex::new(r"装卸货物耗时\s*(\d+)\s*分钟").unwrap();
        let hms: Vec<(u64, u64)> = hm_re
            .captures_iter(&body)
            .filter_map(|c| {
                Some((
                    c.get(1)?.as_str().parse::<u64>().ok()?,
                    c.get(2)?.as_str().parse::<u64>().ok()?,
                ))
            })
            .collect();
        if hms.len() == 2 {
            if let Some(lc) = load_re.captures(&body) {
                let load_m = lc.get(1)?.as_str().parse::<u64>().ok()?;
                let total_m = hms.iter().map(|&(h, m)| h * 60 + m).sum::<u64>() + load_m;
                if body.contains("多少分钟") || body.contains("合计耗时多少分") {
                    return Some((total_m.to_string(), "voyage_minutes"));
                }
            }
        }
    }

    // 5. Break-even production (`固定成本 F，变动成本 V，售价 P，达到收支平衡...至少生产并售出多少`)
    if body.contains("固定成本") && body.contains("变动成本") && body.contains("收支平衡")
    {
        let f_re = Regex::new(r"固定成本为?(?:每月|每年)?\s*(\d+(?:\.\d+)?)").unwrap();
        let v_re = Regex::new(r"变动成本为?\s*(\d+(?:\.\d+)?)").unwrap();
        let p_re = Regex::new(r"售价为?\s*(\d+(?:\.\d+)?)").unwrap();
        if let (Some(fc), Some(vc), Some(pc)) = (
            f_re.captures(&body),
            v_re.captures(&body),
            p_re.captures(&body),
        ) {
            let fixed = fc.get(1)?.as_str().parse::<f64>().ok()?;
            let var = vc.get(1)?.as_str().parse::<f64>().ok()?;
            let price = pc.get(1)?.as_str().parse::<f64>().ok()?;
            if price > var {
                let qty = (fixed / (price - var)).ceil() as u64;
                return Some((qty.to_string(), "break_even"));
            }
        }
    }

    // 6. Pigeonhole balls (`装有8个红球、7个蓝球...至少从箱中一次摸出多少个球，才能保证其中一定有至少5个球颜色相同`)
    if body.contains("摸出多少个球") && body.contains("颜色相同") {
        let ball_re = Regex::new(r"(\d+)\s*个[\u{4e00}-\u{9fff}]{1,2}球").unwrap();
        let target_re = Regex::new(r"至少\s*(\d+)\s*个球颜色相同").unwrap();
        let counts: Vec<u64> = ball_re
            .captures_iter(&body)
            .filter_map(|c| c.get(1)?.as_str().parse::<u64>().ok())
            .collect();
        if counts.len() >= 2 {
            if let Some(tc) = target_re.captures(&body) {
                let k = tc.get(1)?.as_str().parse::<u64>().ok()?;
                if k >= 1 {
                    let worst: u64 = counts.iter().map(|&c| c.min(k - 1)).sum();
                    return Some(((worst + 1).to_string(), "pigeonhole"));
                }
            }
        }
    }

    // 7. Handshakes (`共有 N 人，每个人都与其他 N-1 人握手一次`)
    if body.contains("握手一次") && body.contains("多少次握手") {
        let p_re = Regex::new(r"共有\s*(\d+)\s*人").unwrap();
        if let Some(c) = p_re.captures(&body) {
            let n = c.get(1)?.as_str().parse::<u64>().ok()?;
            return Some(((n * n.saturating_sub(1) / 2).to_string(), "handshake"));
        }
    }

    // 8. Two-pile Nim XOR (`两堆石子，数量分别为 A 颗和 B 颗...拿走最后一颗...第一步必须拿走几颗`)
    if body.contains("两堆石子") && body.contains("最后一颗") {
        let pile_re = Regex::new(r"(\d+)\s*颗").unwrap();
        let piles: Vec<u64> = pile_re
            .captures_iter(&body)
            .filter_map(|c| c.get(1)?.as_str().parse::<u64>().ok())
            .collect();
        if piles.len() >= 2 {
            let (a, b) = (piles[0], piles[1]);
            let x = a ^ b;
            if x != 0 {
                for p in [a, b] {
                    if (p ^ x) < p {
                        return Some(((p - (p ^ x)).to_string(), "nim_xor"));
                    }
                }
            }
        }
    }

    // 9. CRT Congruence (`不少于 L 箱。按每车装 A 箱分装时最后剩 R1 箱...`)
    if body.contains("分装时最后剩") {
        let crt_re = Regex::new(r"每车装\s*(\d+)\s*箱分装时最后剩\s*(\d+)\s*箱").unwrap();
        let lo_re = Regex::new(r"不少于\s*(\d+)\s*箱").unwrap();
        let pairs: Vec<(u64, u64)> = crt_re
            .captures_iter(&body)
            .filter_map(|c| {
                Some((
                    c.get(1)?.as_str().parse::<u64>().ok()?,
                    c.get(2)?.as_str().parse::<u64>().ok()?,
                ))
            })
            .collect();
        if pairs.len() >= 2 {
            let lo = lo_re
                .captures(&body)
                .and_then(|c| c.get(1)?.as_str().parse::<u64>().ok())
                .unwrap_or(1)
                .max(1);
            for x in lo..=(lo + 100_000) {
                if pairs.iter().all(|&(m, r)| m > 0 && x % m == r) {
                    return Some((x.to_string(), "crt"));
                }
            }
        }
    }

    // 10. Road repair payback (`斥资 C 鲸币修路...永久降低 S 鲸币...严格超过修路成本`)
    if body.contains("修路") && body.contains("严格超过修路成本") {
        let c_re = Regex::new(r"斥资\s*(\d+)\s*鲸币").unwrap();
        let s_re = Regex::new(r"降低\s*(\d+)\s*鲸币").unwrap();
        if let (Some(cc), Some(sc)) = (c_re.captures(&body), s_re.captures(&body)) {
            let cost = cc.get(1)?.as_str().parse::<u64>().ok()?;
            let save = sc.get(1)?.as_str().parse::<u64>().ok()?;
            if save > 0 {
                return Some(((cost / save + 1).to_string(), "road_payback"));
            }
        }
    }

    None
}

#[cfg(test)]
mod port_fee_tests {
    use super::solve_port_fee;

    fn body(relief: &str) -> String {
        format!(
            "鲸港入港规章：基础入港费为 200 鲸币；运载 10 单位以内不额外收费，\
             严格超过 10 单位的，加收超重费 50 鲸币。该船是公会成员{relief}。"
        )
    }

    #[test]
    fn guild_member_with_explicit_relief_is_deducted() {
        // 200 (base) + 50 (overweight, 12 > 10) - 30 (relief) = 220
        let p = body("，享半价减免（即减 30 元）").replace("运载 10 单位以内", "运载 12 单位");
        assert_eq!(solve_port_fee(&p).as_deref(), Some("220"));
    }

    #[test]
    fn guild_member_without_relief_phrase_is_not_halved() {
        // No stated relief -> must NOT silently apply base * 0.5.
        let p = body("").replace("运载 10 单位以内", "运载 12 单位");
        assert_eq!(solve_port_fee(&p).as_deref(), Some("250"));
    }
}

#[cfg(test)]
mod incl_excl_tests {
    use super::solve_incl_excl;

    // `…共有 N 人` is matched by BOTH the set extractor and `tot_re`. Only the
    // population clause (`共有40人，`) has no set verb in front of it, so it is
    // the one that must feed `total`; the set counts belong to `set_re2`.
    const SET_PHRASE: &str = "远航南洋的本地船长共有18人，北上天津卫的本地船长共有12人。";

    #[test]
    fn set_count_phrase_is_not_mistaken_for_total() {
        // Population 40, |A|=18, |B|=12, |A∩B|=6 => union = 24.
        // Before the fix `tot_re` read B's own count (`…共有12人`) as the
        // population, so union came out as 12 - 6 = 6 and `…都不…` answered 6
        // instead of 16.
        let p = format!("某港共有40人，{SET_PHRASE}同时远航南洋和北上天津卫的有6人。\
                         问两样都不会的有多少人？");
        assert_eq!(solve_incl_excl(&p).as_deref(), Some("16"));
    }

    #[test]
    fn set_count_phrase_with_total_equal_to_set_is_still_rejected() {
        // Same shape with population 12: |A|+|B|=30 > 12 is impossible, so the
        // solver must decline rather than emit a number.
        let p = format!("某港共有12人，{SET_PHRASE}同时远航南洋和北上天津卫的有6人。\
                         问两样都不会的有多少人？");
        assert_eq!(solve_incl_excl(&p), None);
    }
}
