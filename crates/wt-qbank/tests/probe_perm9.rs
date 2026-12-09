#[test]
fn probe_eight() {
    let p = "八艘船（甲一、甲二、甲三、甲四、甲五、甲六、甲七、甲八）必须同时满足以下全部约束，给出唯一合法排列：\n1) 「甲一」不能与「甲二」相邻\n2) 「甲三」必须排在「甲四」前面\n";
    let r = wt_qbank::solve_extra_logic(p);
    println!("{:?}", r);
}
