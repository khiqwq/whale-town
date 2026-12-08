use std::collections::BTreeMap;
use wt_qbank::*;

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state
}

#[test]
fn fuzz_solvers_no_panic() {
    let atoms = [
        "买",
        "送",
        "折",
        "元",
        "鲸币",
        "个",
        "件",
        "天",
        "小时",
        "每隔",
        "同时",
        "第",
        "井",
        "爬",
        "滑",
        "米",
        "人",
        "握手",
        "箱",
        "吨",
        "两堆石子",
        "颗",
        "分装时最后剩",
        "每车装",
        "不少于",
        "筹备远航装船",
        "最大载重",
        "本金上限",
        "满",
        "减",
        "打",
        "折",
        "甲",
        "乙",
        "丙",
        "真",
        "假",
        "奇数",
        "偶数",
        "汉字",
        "确认",
        "confirm_phrase",
        "I_UNDERSTAND_",
        "【",
        "】",
        "：",
        "。",
        "\n",
        " ",
        "0",
        "1",
        "2",
        "9",
        "10",
        "99",
        "100",
        "999999999999999999999999",
        "18446744073709551615",
        "1.5",
        "7.5",
        "-3",
        "+4",
        "，",
        "、",
        "（",
        "）",
        "(",
        ")",
    ];
    let mut state = 0x12345678u64;
    for _ in 0..20000 {
        let n = (lcg(&mut state) % 40 + 1) as usize;
        let mut s = String::new();
        for _ in 0..n {
            let idx = (lcg(&mut state) as usize) % atoms.len();
            s.push_str(atoms[idx]);
        }
        let _ = strip_exam_header(&s);
        let _ = strip_header_only(&s);
        let _ = annotate_hanzi_counts(&s);
        let _ = solve(&s);
        let _ = solve_with_kind(&s);
        let _ = solve_onboarding_stage3(&s, "note note note");
        let _ = parse_cn_or_int(&s);
        let _ = parse_discount_token(&s);
        let _ = extract_u64s(&s);
        let _ = extract_f64s(&s);
        let mut m = BTreeMap::new();
        m.insert("q".to_string(), s.clone());
        let _ = solve_batch(&m);
    }
}
