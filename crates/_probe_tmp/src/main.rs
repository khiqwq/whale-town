use regex::Regex;
#[derive(Clone, Copy)]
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
    eprintln!("DBG parsed items={:?}", items);
    if items.is_empty() {
        return None;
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
    eprintln!("DBG items={} cons={} rule_lines={}", items.len(), cons.len(), rule_lines);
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
            eprintln!("DBG check_perm len={}", arr.len());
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


fn main() {
  let cn = ["一","二","三","四","五","六","七","八","九","十"];
  for n in 4..=10 {
    let names: Vec<String> = (1..=n).map(|i| format!("{}号", cn[i-1])).collect();
    let body = format!("船（{}）必须同时满足以下全部约束，给出唯一合法排列：\n1) 「{}」不能与「{}」相邻\n2) 「{}」必须排在「{}」前面\n", names.join("、"), names[0], names[1], names[2], names[3]);
    let r = std::panic::catch_unwind(|| solve_permutation_6(&body));
    println!("n={} -> {}", n, match r { Ok(v) => format!("{:?}", v), Err(_) => "PANIC".into() });
  }
}
