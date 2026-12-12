//! Comprehensive test suite for `wt-wo`:
//! 1. `types.rs` schema whitelist, `Verdict` / `WoReceipt` JSON compatibility & `normalize_raw_order`;
//! 2. `expr.rs` zero-dependency AST parser & all 13+ namespaces (`me`, `inv`, `goods`, `wh`/`grid`,
//!    `owned`, `seeds`, `seedq`, `plots`, `gridplot`, `listing`, `merchant`, `subusers`, custom);
//! 3. `lint.rs` 74-verb validation, post exemptions, `EVIDENCE_RE`, `starter:<rid>`, block state machine;
//! 4. `guards.rs` pluggable `GuardPipeline` + all 6 bug-fixed safety guards;
//! 5. `lock.rs` cross-platform atomic lock, 64-bit safe FFI PID liveness & stale lock recovery;
//! 6. `exec.rs` & `check.rs` end-to-end async execution against a local Mock WhaleTown HTTP server,
//!    including `bid` & full-`tc` `move` `check_receipt` bug fixes and CLI entry helpers.

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wt_protocol::{AccountCred, Bookend, CredentialStore};
use wt_wo::*;

// ============================================================================
// Test Helpers & Fixture Builders
// ============================================================================

fn temp_test_dir(prefix: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wt_wo_test_{prefix}_{}_{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn future_deadline() -> String {
    (chrono::Local::now() + chrono::Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string()
}

fn make_order(
    id: &str,
    acct: &str,
    steps: Value,
    pre: Value,
    post: Value,
    why: &str,
    budget: Option<Value>,
) -> Value {
    json!({
        "id": id,
        "acct": acct,
        "deadline": future_deadline(),
        "why": why,
        "budget": budget.unwrap_or_else(|| json!({"coins": 0, "toll": 0, "moves": 0})),
        "pre": pre,
        "do": steps,
        "post": post,
    })
}

fn sample_cred_store() -> CredentialStore {
    let mk = |slug: &str, tok: &str, rid: &str| AccountCred {
        slug: slug.to_string(),
        permanent_token: tok.to_string(),
        resident_id: Some(rid.to_string()),
        nickname: Some(slug.to_string()),
        assigned_town: Some("A".to_string()),
        base_url: None,
        created_at: None,
        extra: HashMap::new(),
    };
    CredentialStore::from_accounts([
        mk("mfarm", "tok-mfarm", "res_aa0000000001"),
        mk("mshop", "tok-mshop", "res_aa0000000002"),
        mk("my3", "tok-my3", "res_aa0000000003"),
        mk("my5", "tok-my5", "res_aa0000000005"),
        mk("mdip", "tok-mdip", "res_aa0000000006"),
    ])
}

fn write_test_creds(cred_dir: &PathBuf) {
    fs::create_dir_all(cred_dir).unwrap();
    let entries = [
        ("mfarm", "tok-mfarm-secret-token", "res_aa0000000001"),
        ("mshop", "tok-mshop-secret-token", "res_aa0000000002"),
        ("my3", "tok-my3-secret-token", "res_aa0000000003"),
        ("my5", "tok-my5-secret-token", "res_aa0000000005"),
        ("mdip", "tok-mdip-secret-token", "res_aa0000000006"),
    ];
    for (slug, tok, rid) in entries {
        fs::write(
            cred_dir.join(format!("{slug}.json")),
            serde_json::to_string(&json!({
                "permanent_token": tok,
                "resident_id": rid,
                "nickname": slug,
                "assigned_town": "A"
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

// ============================================================================
// 1. Unit Tests: `types.rs` & `normalize_raw_order`
// ============================================================================

#[test]
fn test_normalize_raw_order_and_verdict_serialization() {
    let raw = json!({
        "id": "WO-1207-001",
        "acct": "mfarm",
        "deadline": future_deadline(),
        "why": "跨区送果 tape:1",
        "budget": {"tc": 35},
        "pre": null,
        "do": [
            {"verb": "eat", "dish": "roasted_potato", "quantity": 2, "src": "me"},
            {"verb": "move", "to": "3,3"},
            {"verb": "move", "args": {"to": "3,4"}},
            {"verb": "withdraw", "grid": "A:3,4:0,0", "resource": "SALT", "qty": 4},
            {"verb": "repair", "to": "3,3", "tier": "small", "road_name": "非法小修路名"},
            {"verb": "propagate", "species": "spd_aa00000001", "resource": "wood"}
        ],
        "post": null
    });

    let norm = normalize_raw_order(&raw);
    assert_eq!(norm["budget"], json!({"coins": 0, "toll": 35, "moves": 0}));
    assert_eq!(norm["pre"], json!([]));
    assert_eq!(norm["post"], json!([]));

    let steps = norm["do"].as_array().unwrap();
    assert_eq!(
        steps[0],
        json!({"eat": {"food": "roasted_potato", "qty": 2}})
    );
    assert_eq!(steps[1], json!({"move": {"to": "3,3"}}));
    assert_eq!(steps[2], json!({"move": {"to": "3,4"}}));
    assert_eq!(
        steps[3],
        json!({"withdraw": {"grid": "A:3,4:0,0", "salt": 4}})
    );
    assert_eq!(steps[4], json!({"repair": {"to": "3,3", "tier": "small"}}));
    assert_eq!(
        steps[5],
        json!({"propagate": {"species": "spd_aa00000001", "resource": "WOOD"}})
    );

    // All Verdict variants serialize as flat strings compatible with legacy wo.py
    let cases = [
        (Verdict::Ok, "OK", 0),
        (Verdict::DryOk, "DRY_OK", 0),
        (Verdict::Reject, "REJECT", 2),
        (Verdict::NotExecutor, "NOT_EXECUTOR", 2),
        (Verdict::Locked, "LOCKED", 1),
        (Verdict::AlreadyDone, "ALREADY_DONE", 1),
        (Verdict::Escalate, "ESCALATE", 1),
        (Verdict::FailPre, "FAIL_PRE", 1),
        (Verdict::DryFailPre, "DRY_FAIL_PRE", 1),
        (Verdict::FailGuard, "FAIL_GUARD", 1),
        (Verdict::DryFailGuard, "DRY_FAIL_GUARD", 1),
        (
            Verdict::FailExec("WRONG_BLOCK".into()),
            "FAIL_EXEC(WRONG_BLOCK)",
            1,
        ),
        (Verdict::FailPost, "FAIL_POST", 1),
    ];
    for (v, expected_str, expected_code) in cases {
        let ser = serde_json::to_value(&v).unwrap();
        assert_eq!(ser, json!(expected_str));
        let back: Verdict = serde_json::from_value(ser).unwrap();
        assert_eq!(back, v);
        assert_eq!(v.exit_code(), expected_code);
    }
}

#[test]
fn test_top_level_whitelist_rejects_unknown_fields() {
    let store = sample_cred_store();
    let opts = LintOptions::default();

    let mut raw = make_order(
        "WO-T-extra",
        "mfarm",
        json!([{"gather": {}}]),
        json!([]),
        json!(["delta(inv.ore) >= 0"]),
        "采矿 tape:1",
        None,
    );
    raw.as_object_mut()
        .unwrap()
        .insert("unexpected_key".into(), json!(42));

    // Both `lint_json` and `lint_order` (via `WorkOrder` serde round-trip) catch unknown top-level keys!
    let rep_json = lint_json(&raw, None, &store, &opts);
    assert!(rep_json
        .errors
        .iter()
        .any(|e| e.contains("未知顶层字段") && e.contains("unexpected_key")));

    let typed: WorkOrder = serde_json::from_value(raw).unwrap();
    let rep_typed = lint_order(&typed, None, &store, &opts);
    assert!(rep_typed
        .errors
        .iter()
        .any(|e| e.contains("未知顶层字段") && e.contains("unexpected_key")));
}

// ============================================================================
// 2. Unit Tests: `expr.rs` AST Parser & All `Snapshot` Namespaces
// ============================================================================

#[test]
fn test_ast_parser_and_all_namespaces_including_subusers_and_custom() {
    let me_before = json!({
        "resident_id": "res_aa0000000001",
        "nickname": "农",
        "current_block": "6,4",
        "hunger": 250,
        "coins": 100,
        "travel_credit": 40,
        "voluntary_offline": false,
        "land_tax_auto_pay": {"enabled": false},
        "inventory": {
            "ORE": 10,
            "WOOD": 20,
            "SALT": 5,
            "FRUIT": 3,
            "cargo": [
                {"goods_code": "POTATO", "quality_tier": "FINE", "quantity": 6},
                {"goods_code": "POTATO", "quality_tier": "NORMAL", "quantity": 4}
            ],
            "used_weight": 48,
            "max_weight": 144
        },
        "starter_warehouse": {
            "grid_id": "starter:res_aa0000000001",
            "block_id": "3,3",
            "owner_id": "res_aa0000000001",
            "building_type": "STARTER_WAREHOUSE",
            "capacity": 100,
            "storage": {"ORE": 2, "WOOD": 0, "SALT": 0, "FRUIT": 0, "goods": [], "used": 2}
        },
        "owned_grids": [
            {
                "grid_id": "A:6,4:0,0",
                "block_id": "6,4",
                "owner_id": "res_aa0000000001",
                "building_type": "WAREHOUSE",
                "capacity": 200,
                "storage": {
                    "ORE": 30,
                    "WOOD": 15,
                    "SALT": 5,
                    "FRUIT": 0,
                    "goods": [{"goods_code": "CORN", "quality_tier": "RARE", "quantity": 7}],
                    "used": 57
                }
            },
            {
                "grid_id": "A:6,4:5,5",
                "block_id": "6,4",
                "owner_id": "res_aa0000000001",
                "building_type": "WAREHOUSE",
                "capacity": 200
                // `storage` intentionally omitted -> `storage_unknown == true`!
            }
        ],
        "authorized_grids": [],
        "seeds": [
            {"species_id": "spd_aa000001", "crop_code": "POTATO", "quality_tier": "FINE", "quantity": 4, "remaining_uses": 50}
        ],
        "farm_plots": [
            {"plot_id": "plt_aa000001", "grid_id": "A:6,4:1,0", "crop_code": "POTATO", "status": "READY", "yield_qty": 9}
        ],
        "subusers": [
            {"subuser_id": "sub_whale01", "species_code": "W01_WHALE", "level": 5, "star": 2, "bound": true}
        ]
    });

    let mut snap_before = Snapshot::from_me_json(&me_before);
    let mut lst_map = BTreeMap::new();
    lst_map.insert(
        "lst_aa000001".into(),
        parse_listing_entry(
            json!({"listing_id": "lst_aa000001", "side": "BUY_GOODS", "price_coins": 80, "quantity": 4, "status": "OPEN", "block_id": "6,4"})
                .as_object()
                .unwrap(),
        ),
    );
    snap_before.ingest_listings(lst_map);

    let mut mrc_map = BTreeMap::new();
    mrc_map.insert(
        "mrc_aa000001".into(),
        parse_merchant_entry(
            json!({"merchant_order_id": "mrc_aa000001", "block_id": "6,4", "status": "BIDDING", "item_code": "WOOD", "quantity": 20})
                .as_object()
                .unwrap(),
        ),
    );
    snap_before.ingest_merchants(mrc_map);

    // Custom namespace registration test
    register_custom_namespace("weather", None);
    snap_before
        .custom
        .insert("weather".into(), json!({"wind": 3, "state": "CALM"}));

    let mut snap_after = snap_before.clone();
    snap_after.me.coins = Some(180);
    snap_after.me.sync_fields();
    snap_after.inv.as_mut().unwrap().insert("ore".into(), 25);
    snap_after
        .subusers
        .as_mut()
        .unwrap()
        .get_mut("sub_whale01")
        .unwrap()
        .insert("level".into(), json!(8));

    let true_assertions = [
        r#"me.block == "6,4""#,
        r#"'6,4' == me['block']"#,
        r#"me.auto_pay_tax == False"#,
        r#"me.auto_pay_tax == false"#,
        r#"me.sleep_block == null"#,
        r#"me.sleep_block == None"#,
        // Compatibility rewrites on `me.*` (`snap_before` had ore=10, `snap_after` updated ore=25 -> ALL=53)
        r#"before(me.ore) == 10"#,
        r#"me.ore == 25"#,
        r#"me.inv.ALL == 53"#,
        r#"inv.ORE == 25"#,
        r#"inv.missing_res == 0"#,
        r#"me.goods.POTATO.FINE == 6"#,
        r#"goods.POTATO.ALL == 10"#,
        r#"goods.UNKNOWN_DISH.RARE == 0"#,
        r#"goods.ALL == 10"#,
        // `wh` & alias `grid`
        r#"wh["A:6,4:0,0"].ore == 30"#,
        r#"grid["A:6,4:0,0"].goods.CORN.RARE == 7"#,
        r#"grid["A:6,4:0,0"].goods.CORN.FINE == 0"#,
        // `owned` excludes `starter:` and defaults to `false`
        r#"owned["A:6,4:0,0"] == true"#,
        r#"owned["A:6,4:9,9"] == false"#,
        r#"owned["starter:res_aa0000000001"] == false"#,
        // `seeds` & `seedq` (including vanished species default)
        r#"seeds["spd_aa000001"].quantity == 4"#,
        r#"seeds["spd_vanished99"].quantity == 0"#,
        r#"seeds["spd_vanished99"].gone == true"#,
        r#"seedq.POTATO == 4"#,
        r#"seedq.TOMATO == 0"#,
        // `plots` & `gridplot`
        r#"plots["plt_aa000001"].status == "READY""#,
        r#"plots["plt_missing99"].status == "NONE""#,
        r#"gridplot["A:6,4:1,0"].yield == 9"#,
        r#"gridplot["A:6,4:2,2"].status == "EMPTY""#,
        // `listing` & `merchant`
        r#"listing["lst_aa000001"].unit_price == 20.0"#,
        r#"listing["lst_gone9999"].status == "GONE""#,
        r#"merchant["mrc_aa000001"].status == "BIDDING""#,
        r#"merchant["mrc_gone9999"].status == "GONE""#,
        // v1.5 `subusers` + custom namespace + arithmetic + `delta`/`before`
        r#"subusers["sub_whale01"].level == 8"#,
        r#"subusers["sub_whale01"].star == 2"#,
        r#"subusers["sub_missing"].status == "GONE""#,
        r#"delta(subusers["sub_whale01"].level) == 3"#,
        r#"before(me.coins) + 80 == me.coins"#,
        r#"delta(me.ore) == +15"#,
        r#"-delta(me.coins) == -80"#,
        r#"weather.wind + 2 == 5"#,
    ];

    for src in true_assertions {
        let ca = CompiledAssertion::compile(src, true)
            .unwrap_or_else(|e| panic!("failed to compile {src}: {e}"));
        let res = evaluate_assertion(&ca, &snap_after, Some(&snap_before));
        assert_eq!(res.ok, Some(true), "assertion failed: {src} -> {res:?}");
    }

    // `storage_unknown` on `A:6,4:5,5` MUST produce `ok: None` (`UNKNOWN`) for storage fields,
    // while `building` metadata still resolves!
    let unk_storage =
        CompiledAssertion::compile(r#"wh["A:6,4:5,5"].goods.POTATO.FINE >= 0"#, false).unwrap();
    let unk_res = evaluate_assertion(&unk_storage, &snap_before, None);
    assert_eq!(unk_res.ok, None);
    assert!(unk_res.error.as_deref().unwrap_or("").contains("UNKNOWN"));

    let known_meta =
        CompiledAssertion::compile(r#"wh["A:6,4:5,5"].building == "WAREHOUSE""#, false).unwrap();
    assert_eq!(
        evaluate_assertion(&known_meta, &snap_before, None).ok,
        Some(true)
    );

    // Syntax & policy rejections
    assert!(CompiledAssertion::compile("delta(me.hunger) > 0", false)
        .unwrap_err()
        .to_string()
        .contains("前置断言里不能用"));
    assert!(CompiledAssertion::compile("10 < me.hunger < 500", false).is_err());
    assert!(CompiledAssertion::compile("unknown_ns.foo == 1", false).is_err());
}

// ============================================================================
// 3. Unit Tests: `lint.rs` Static Checks, 74 Verbs & Configurable Grid Dim
// ============================================================================

#[test]
fn test_lint_rules_starter_shapes_presence_evidence_and_v15_exemptions() {
    let store = sample_cred_store();
    let opts = LintOptions::default();

    // 1. Foreign starter locker rejected
    let w_starter = make_order(
        "WO-T-starter",
        "mfarm",
        json!([{"withdraw": {"grid": "starter:res_aa0000000002", "fruit": 5}}]),
        json!([r#"me.block == "3,3""#]),
        json!(["delta(inv.fruit) == 5"]),
        "测试 tape:unit",
        None,
    );
    let rep = lint_json(&w_starter, None, &store, &opts);
    assert!(rep.errors.iter().any(|e| e.contains("个人储物柜仅限本人")));

    // 2. Multiple shape errors collected in one pass
    let w_bad = make_order(
        "WO-T-bad",
        "mfarm",
        json!([
            {"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1}},
            {"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1}},
            {"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1}},
            {"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1}},
            {"fly": {}},
            {"eat": {"food": "最饿的那份", "tier": "FINE", "qty": 1, "color": "red"}}
        ]),
        json!(["delta(me.hunger) > 0"]),
        json!([]),
        "测试 tape:unit",
        None,
    );
    let joined = lint_json(&w_bad, None, &store, &opts).errors.join(" | ");
    for needle in [
        "超过上限",
        "未知动词",
        "未知参数",
        "参数必须是值",
        "前置断言里不能用",
        "post 断言",
    ] {
        assert!(
            joined.contains(needle),
            "expected {needle:?} in lint errors: {joined}"
        );
    }

    // 3. Block presence & matching grid block
    let mut w_blk = make_order(
        "WO-T-blk",
        "mfarm",
        json!([{"withdraw": {"grid": "A:6,4:0,0", "salt": 1}}]),
        json!([]),
        json!(["delta(inv.salt) == 1"]),
        "测试 tape:unit",
        None,
    );
    assert!(lint_json(&w_blk, None, &store, &opts)
        .errors
        .iter()
        .any(|e| e.contains(r#"me.block == "X,Y""#)));
    w_blk["pre"] = json!([r#"me.block == "3,3""#]);
    assert!(lint_json(&w_blk, None, &store, &opts)
        .errors
        .iter()
        .any(|e| e.contains("在 6,4，但按工单此时人在 3,3")));

    // 4. Evidence required for spending, exempted for team coinless transfer
    let w_ev = make_order(
        "WO-T-ev",
        "mshop",
        json!([{"fill": {"listing": "lst_aa00000001", "min_price": 60}}]),
        json!([r#"me.block == "3,3""#]),
        json!(["delta(me.coins) == 75"]),
        "卖货没写证据编号",
        None,
    );
    assert!(lint_json(&w_ev, None, &store, &opts)
        .errors
        .iter()
        .any(|e| e.contains("why 必须引用证据")));

    let w_team_xfer = make_order(
        "WO-T-txfer",
        "mshop",
        json!([{"transfer": {"to": "my3", "fruit": 2}}]),
        json!([r#"me.block == "3,3""#]),
        json!(["delta(inv.fruit) == -2"]),
        "给同块队友分果保命",
        None,
    );
    assert!(lint_json(&w_team_xfer, None, &store, &opts).is_ok());

    // 5. Base resource in BUY_GOODS rejected; RUBBER in SELL_GOODS allowed; 4-hop moves allowed
    let w_lst_bad = make_order(
        "WO-T-lstbad",
        "my5",
        json!([{"list": {"grid": "A:6,4:7,7", "side": "BUY_GOODS", "goods": "FRUIT", "qty": 5, "price": 30}}]),
        json!([r#"me.block == "6,4""#]),
        json!(["delta(me.coins) == -30"]),
        "6,4 买果 A:6,4:7,7",
        Some(json!({"coins": 30, "toll": 0, "moves": 0})),
    );
    assert!(lint_json(&w_lst_bad, None, &store, &opts)
        .errors
        .iter()
        .any(|e| e.contains("基础资源") && e.contains("BUY_RESOURCE")));

    let w_four_hop = make_order(
        "WO-T-4hop",
        "mfarm",
        json!([
            {"move": {"to": "5,4"}},
            {"move": {"to": "4,4"}},
            {"move": {"to": "3,4"}},
            {"move": {"to": "3,3"}}
        ]),
        json!([r#"me.block == "6,4""#]),
        json!([r#"me.block == "3,3""#]),
        "跨区回 3,3 tape:route",
        Some(json!({"coins": 0, "toll": 120, "moves": 4})),
    );
    assert!(lint_json(&w_four_hop, None, &store, &opts).is_ok());

    // 6. New v1.5 post-exempt verbs (`broadcast`, `inbox_dismiss`, `forum_unlock`, `forum_close`,
    //    `expedition_talk`, `expedition_deliver_cookie`, `arena_cancel`)
    let v15_exempt_cases = [
        (
            json!([{"broadcast": {"message": "翡翠古林收木头"}}]),
            json!([]),
        ),
        (json!([{"inbox_dismiss": {"peer": "my3"}}]), json!([])),
        (json!([{"forum_unlock": {"post": "fp_123456"}}]), json!([])),
        (
            json!([{"forum_close": {"post": "fp_123456", "reason": "已收齐"}}]),
            json!([]),
        ),
        (
            json!([{"expedition_talk": {"starter": "W01_WHALE"}}]),
            json!([r#"me.block == "6,6""#]),
        ),
        (
            json!([{"expedition_deliver_cookie": {"npc": "npc_baker"}}]),
            json!([r#"me.block == "3,3""#]),
        ),
        (
            json!([{"arena_cancel": {"duel": "duel_123456"}}]),
            json!([]),
        ),
    ];
    for (idx, (steps, pre)) in v15_exempt_cases.into_iter().enumerate() {
        let w = make_order(
            &format!("WO-T-v15ex-{idx}"),
            "mfarm",
            steps,
            pre,
            json!([]),
            "v1.5 动作 fp_123456 duel_123456",
            None,
        );
        let r = lint_json(&w, None, &store, &opts);
        assert!(r.is_ok(), "case {idx} failed lint: {:?}", r.errors);
    }

    // 7. Configurable 9x9 map (`grid_dim = 9`, `spawn_block = "4,4"`)
    let opts_9 = LintOptions::default().with_grid_dim(9);
    let w_9x9 = make_order(
        "WO-T-9x9",
        "mfarm",
        json!([
            {"withdraw": {"grid": "starter:res_aa0000000001", "ore": 2}},
            {"move": {"to": "5,4"}},
            {"move": {"to": "6,4"}},
            {"move": {"to": "7,4"}},
            {"move": {"to": "8,4"}},
            {"deposit": {"grid": "A:8,4:0,0", "ore": 2}}
        ]),
        json!([r#"me.block == "4,4""#]),
        json!([r#"me.block == "8,4""#]),
        "9x9 储物柜运往 8,4 A:8,4:0,0",
        Some(json!({"coins": 0, "toll": 100, "moves": 4})),
    );
    assert!(lint_json(&w_9x9, None, &store, &opts_9).is_ok());
}

// ============================================================================
// 4. Unit Tests: `guards.rs` Pluggable Pipeline & Major Bug Fixes (#5 & #6)
// ============================================================================

#[test]
fn test_guards_eat_recovery_multihop_toll_vehicle_max_toll_coin_budget_and_custom_guard() {
    let store = sample_cred_store();
    let tmp = temp_test_dir("guards");
    let cfg = WoConfig::from_env()
        .with_state_dir(tmp.join("state"))
        .with_cred_dir(tmp.join("creds"));

    // Resident starts at hunger = 62 (cannot even move 1 hop without eating!),
    // equipped with a rail train (`vehicle_max_toll = 15`, `vehicle_dur = 10`),
    // `tc = 20`, `coins = 30`.
    let me_val = json!({
        "resident_id": "res_aa0000000001",
        "current_block": "6,4",
        "hunger": 62,
        "coins": 30,
        "travel_credit": 20,
        "equipped": {
            "vehicle": {"item_id": "itm_train01", "recipe_id": "xl_vehicle", "durability": 10, "max_toll": 15}
        },
        "recent_meals": ["ROASTED_POTATO"],
        "inventory": {"ORE": 0, "WOOD": 0, "SALT": 0, "FRUIT": 5, "cargo": []}
    });
    let mut snap = Snapshot::from_me_json(&me_val);
    let mut adj = BTreeMap::new();
    adj.insert("5,4".into(), 12);
    snap.adjacent_roads = Some(adj);
    snap.road_tolls.insert(("6,4".into(), "5,4".into()), 12);
    snap.road_tolls.insert(("5,4".into(), "4,4".into()), 14);
    snap.road_tolls.insert(("4,4".into(), "3,4".into()), 22); // > max_toll 15!

    // Case A: Eating FINE ROASTED_POTATO (with 1 picky repeat -> 81 * 0.5 = +41 -> hunger 103)
    // allows 2 hops (103 - 10 = 93 >= 60), whereas old buggy +10 guard would have failed or mis-estimated!
    // Total 2-hop toll = 12 + 14 = 26.
    let w_eat_move = make_order(
        "WO-G-eatmv",
        "mfarm",
        json!([
            {"eat": {"food": "ROASTED_POTATO", "tier": "FINE", "qty": 1}},
            {"move": {"to": "5,4"}},
            {"move": {"to": "4,4"}}
        ]),
        json!([r#"me.block == "6,4""#]),
        json!([r#"me.block == "4,4""#]),
        "吃完熟食走两跳 tape:1",
        Some(json!({"coins": 0, "toll": 20, "moves": 2})), // budget.toll = 20 < 26!
    );
    let lint_a = lint_json(&w_eat_move, None, &store, &cfg.lint_options);
    assert!(lint_a.is_ok());
    let fails_a = GuardPipeline::run(&lint_a, &snap, &cfg, &store);
    // Multi-hop toll sum (12 + 14 = 26 > 20) MUST be caught even though hop 1 (12 <= 20) was within budget!
    assert_eq!(fails_a.len(), 1, "unexpected fails: {fails_a:?}");
    assert!(fails_a[0].contains("累计路费 26 超出 budget.toll=20"));

    // Increase budget.toll to 30 (wallet has tc 20 + coins 30 = 50 >= 26) -> passes cleanly!
    let mut w_eat_move_ok = w_eat_move.clone();
    w_eat_move_ok["budget"]["toll"] = json!(30);
    let lint_ok = lint_json(&w_eat_move_ok, None, &store, &cfg.lint_options);
    assert!(GuardPipeline::run(&lint_ok, &snap, &cfg, &store).is_empty());

    // Case B: Hop 3 (`4,4 -> 3,4`, toll = 22) exceeds `vehicle_max_toll = 15` AND total toll 48 > wallet if coins=5!
    snap.me.coins = Some(5); // tc 20 + coins 5 = 25 < 48!
    snap.me.sync_fields();
    let w_veh_block = make_order(
        "WO-G-veh",
        "mfarm",
        json!([
            {"eat": {"food": "VOYAGER_BENTO", "tier": "NORMAL", "qty": 1}},
            {"move": {"to": "5,4"}},
            {"move": {"to": "4,4"}},
            {"move": {"to": "3,4"}}
        ]),
        json!([r#"me.block == "6,4""#]),
        json!([r#"me.block == "3,4""#]),
        "重车闯高路费 tape:2",
        Some(json!({"coins": 0, "toll": 60, "moves": 3})),
    );
    let lint_veh = lint_json(&w_veh_block, None, &store, &cfg.lint_options);
    let fails_veh = GuardPipeline::run(&lint_veh, &snap, &cfg, &store);
    assert!(
        fails_veh.iter().any(|f| f.contains("max_toll=15")),
        "missing max_toll guard: {fails_veh:?}"
    );
    assert!(
        fails_veh.iter().any(|f| f.contains("路费不足")),
        "missing wallet toll affordability guard: {fails_veh:?}"
    );

    // Case C: CoinBudgetGuard sums `forum_post(PAID=20) + forum_reply(5) + arena_challenge(wager=100) + build(WAREHOUSE=1500) = 1625`
    let w_coins = make_order(
        "WO-G-coins",
        "mfarm",
        json!([
            {"forum_post": {"title": "测试付费帖", "content": "内容", "post_type": "PAID", "read_price": 50}},
            {"forum_reply": {"post": "fp_123456", "content": "顶帖"}},
            {"arena_challenge": {"opponent": "mshop", "squad": ["sub_whale01"], "type": "WAGER", "wager": 100}}
        ]),
        json!([r#"me.block == "6,4""#]),
        json!([]),
        "测试鲸币汇总 fp_123456",
        Some(json!({"coins": 120, "toll": 0, "moves": 0})), // 20 + 5 + 100 = 125 > 120!
    );
    let lint_coins = lint_json(&w_coins, None, &store, &cfg.lint_options);
    assert!(lint_coins.is_ok(), "{:?}", lint_coins.errors);
    let fails_coins = GuardPipeline::run(&lint_coins, &snap, &cfg, &store);
    assert!(
        fails_coins
            .iter()
            .any(|f| f.contains("预计花费 125 币超出 budget.coins=120")),
        "unexpected coin guard output: {fails_coins:?}"
    );

    // Case D: Propagate + Plant in same work order (`quantity = 1` -> `propagate` makes 2 -> `plant` allowed!)
    // plus `allow_public_farm = true` toggle!
    let mut snap_farm = Snapshot::from_me_json(&json!({
        "resident_id": "res_aa0000000001",
        "current_block": "6,4",
        "hunger": 300,
        "seeds": [
            {"species_id": "spd_rare0001", "crop_code": "WHALE_BLOSSOM", "quantity": 1, "remaining_uses": 5},
            {"species_id": "spd_tail0002", "crop_code": "POTATO", "quantity": 1, "remaining_uses": 0}
        ],
        "owned_grids": [],
        "authorized_grids": []
    }));
    snap_farm.rebuild_owned();

    let w_prop_plant = make_order(
        "WO-G-prop",
        "mfarm",
        json!([
            {"propagate": {"species": "spd_rare0001", "resource": "WOOD"}},
            {"plant": {"species": "spd_rare0001", "grid": "A:6,4:3,3"}},
            {"plant": {"species": "spd_tail0002", "grid": "A:6,4:3,4"}}
        ]),
        json!([r#"me.block == "6,4""#]),
        json!([r#"seeds["spd_tail0002"].quantity == 0"#]),
        "扩繁并种尾粒 A:6,4:3,3",
        None,
    );
    let lint_pp = lint_json(&w_prop_plant, None, &store, &cfg.lint_options);
    // With default `allow_public_farm = false`, seed anti-extinction passes for BOTH, while public farm blocks!
    let fails_priv = GuardPipeline::run(&lint_pp, &snap_farm, &cfg, &store);
    assert!(!fails_priv.iter().any(|f| f.contains("防灭绝")));
    assert_eq!(fails_priv.len(), 2);

    // With `allow_public_farm = true`, passes completely!
    let cfg_pub = cfg.clone().with_allow_public_farm(true);
    assert!(GuardPipeline::run(&lint_pp, &snap_farm, &cfg_pub, &store).is_empty());

    // Case E: Custom pluggable GuardRule via `GuardRegistry::register_custom_guard`
    struct NoGatherInPlazaGuard;
    impl GuardRule for NoGatherInPlazaGuard {
        fn name(&self) -> &'static str {
            "no_gather_in_plaza"
        }
        fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
            for (idx, s) in ctx.lint.core_steps().iter().enumerate() {
                if s.verb == "gather" && ctx.block_before_core_step(idx) == Some("3,3") {
                    return Err("自定义守卫拦截：禁止在 3,3 中心广场采集".to_string());
                }
            }
            Ok(())
        }
    }

    let custom_reg = GuardRegistry::with_builtins();
    custom_reg.register_custom_guard(NoGatherInPlazaGuard);
    let snap_plaza = Snapshot::from_me_json(&json!({
        "resident_id": "res_aa0000000001",
        "current_block": "3,3",
        "hunger": 300
    }));
    let w_gather = make_order(
        "WO-G-cust",
        "mfarm",
        json!([{"gather": {}}]),
        json!([r#"me.block == "3,3""#]),
        json!(["delta(inv.ore) >= 0"]),
        "广场采集 tape:1",
        None,
    );
    let lint_g = lint_json(&w_gather, None, &store, &cfg.lint_options);
    let fails_custom =
        GuardPipeline::run_with_registry(&custom_reg, &lint_g, &snap_plaza, &cfg, &store);
    assert_eq!(
        fails_custom,
        vec!["自定义守卫拦截：禁止在 3,3 中心广场采集".to_string()]
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_guard_pipeline_reexports_empty_single_and_aggregated_guards() {
    let store = sample_cred_store();
    let tmp = temp_test_dir("guards_pipeline");
    let cfg = WoConfig::from_env()
        .with_state_dir(tmp.join("state"))
        .with_cred_dir(tmp.join("creds"));
    let snap = Snapshot::from_me_json(&json!({
        "resident_id": "res_aa0000000001",
        "current_block": "6,4",
        "hunger": 300,
    }));
    let w = make_order(
        "WO-G-pipe",
        "mfarm",
        json!([{"gather": {}}]),
        json!([r#"me.block == "6,4""#]),
        json!(["delta(inv.ore) >= 0"]),
        "守卫流水线导出 tape:1",
        None,
    );
    let lint = lint_json(&w, None, &store, &cfg.lint_options);
    assert!(lint.is_ok(), "{:?}", lint.errors);

    // 1. 无守卫：空 registry 不拦截。
    let empty_reg = GuardRegistry::empty();
    assert!(empty_reg.is_empty());
    assert!(GuardPipeline::run_with_registry(&empty_reg, &lint, &snap, &cfg, &store).is_empty());

    // 2. 单守卫拦截：唯一一条失败即为该守卫的消息。
    struct AlwaysReject;
    impl GuardRule for AlwaysReject {
        fn name(&self) -> &'static str {
            "always_reject"
        }
        fn check(&self, _ctx: &mut GuardContext<'_>) -> Result<(), String> {
            Err("单守卫拦截".to_string())
        }
    }
    let single_reg = GuardRegistry::empty();
    single_reg.register_custom_guard(AlwaysReject);
    assert_eq!(single_reg.len(), 1);
    assert_eq!(
        GuardPipeline::run_with_registry(&single_reg, &lint, &snap, &cfg, &store),
        vec!["单守卫拦截".to_string()]
    );

    // 3. 流水线不短路：首个守卫失败后，后续守卫仍执行且失败信息全部聚合。
    struct RejectAndRecord;
    impl GuardRule for RejectAndRecord {
        fn name(&self) -> &'static str {
            "reject_and_record"
        }
        fn check(&self, ctx: &mut GuardContext<'_>) -> Result<(), String> {
            ctx.push_failure("附加失败");
            Err("主失败".to_string())
        }
    }
    let multi_reg = GuardRegistry::empty();
    multi_reg.register_custom_guard(AlwaysReject);
    multi_reg.register_custom_guard(RejectAndRecord);
    multi_reg.register_custom_guard(RejectAndRecord); // 同名替换，不重复追加
    assert_eq!(multi_reg.len(), 2);
    assert_eq!(
        GuardPipeline::run_with_registry(&multi_reg, &lint, &snap, &cfg, &store),
        vec![
            "单守卫拦截".to_string(),
            "主失败".to_string(),
            "附加失败".to_string()
        ]
    );

    // 导出的 `global_guard_registry` 注册了 6 条内置守卫，且 `GuardPipeline::run` 可执行。
    assert_eq!(global_guard_registry().len(), 6);
    let _ = GuardPipeline::run(&lint, &snap, &cfg, &store);

    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// 5. Unit Tests: `lock.rs` Cross-Platform Lock, PID Liveness & Stale Cleanup
// ============================================================================

#[test]
fn test_cross_platform_account_lock_and_pid_liveness() {
    let tmp = temp_test_dir("lock");
    let locks_dir = tmp.join("locks");

    assert!(is_pid_alive(std::process::id()));
    assert!(!is_pid_alive(0));
    assert!(!is_pid_alive(99_999_991));

    // 1. Acquire live lock and verify JSON schema `{pid, wo_id, host, since, ttl_sec: 900, by: "wt-wo/2.0"}`
    let guard = acquire_account_lock(&locks_dir, "mfarm", "WO-LOCK-1", 900).unwrap();
    let raw_lock: Value = serde_json::from_str(&fs::read_to_string(guard.path()).unwrap()).unwrap();
    assert_eq!(raw_lock["pid"], json!(std::process::id()));
    assert_eq!(raw_lock["wo_id"], json!("WO-LOCK-1"));
    assert_eq!(raw_lock["ttl_sec"], json!(900));
    assert_eq!(raw_lock["by"], json!("wt-wo/2.0"));

    // 2. Concurrent acquisition while held MUST return `Err(LockHeldError)`
    let held_err = acquire_account_lock(&locks_dir, "mfarm", "WO-LOCK-2", 900).unwrap_err();
    assert!(held_err.format_detail().contains("WO-LOCK-1"));

    // 3. Drop guard -> file removed -> next acquire succeeds
    drop(guard);
    assert!(!locks_dir.join("mfarm.lock").exists());

    // 4. Stale lock from dead PID on same host is automatically cleaned up and replaced
    fs::write(
        locks_dir.join("mfarm.lock"),
        serde_json::to_string(&json!({
            "pid": 99_999_991u32,
            "wo_id": "WO-DEAD",
            "host": current_hostname(),
            "since": now_epoch_f64(),
            "ttl_sec": 900,
            "by": "wt-wo/2.0"
        }))
        .unwrap(),
    )
    .unwrap();
    let recovered = acquire_account_lock(&locks_dir, "mfarm", "WO-RECOVERED", 900).unwrap();
    let rec_val: Value =
        serde_json::from_str(&fs::read_to_string(recovered.path()).unwrap()).unwrap();
    assert_eq!(rec_val["wo_id"], json!("WO-RECOVERED"));
    drop(recovered);

    // 5. Expired TTL lock (even from live PID on remote host) is cleaned up
    fs::write(
        locks_dir.join("mfarm.lock"),
        serde_json::from_value::<Value>(json!({
            "pid": std::process::id(),
            "wo_id": "WO-EXPIRED",
            "host": "remote-node",
            "since": now_epoch_f64() - 1200.0,
            "ttl_sec": 900,
            "by": "wt-wo/2.0"
        }))
        .unwrap()
        .to_string(),
    )
    .unwrap();
    let after_ttl = acquire_account_lock(&locks_dir, "mfarm", "WO-FRESH", 900).unwrap();
    drop(after_ttl);

    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// 6. End-to-End Async Mock WhaleTown Server Tests (`WoExecutor` & `check_receipt`)
// ============================================================================

#[derive(Clone)]
struct MockResident {
    rid: String,
    nickname: String,
    block: String,
    hunger: i64,
    coins: i64,
    tc: i64,
    sleeping: bool,
    sleep_since: f64,
    quota_used: i64,
    auto_pay: bool,
    inv: BTreeMap<String, i64>,
    cargo: BTreeMap<(String, String), i64>,
    seeds: BTreeMap<String, Value>,
    ledger: Vec<Value>,
}

struct MockTownState {
    seq: i64,
    accts: HashMap<String, MockResident>, // token -> resident
    grids: BTreeMap<String, Value>,
    plots: BTreeMap<String, Value>,
    listings: BTreeMap<String, Value>,
    merchants: BTreeMap<String, Value>,
    tolls: HashMap<(String, String), i64>,
    transfers: Vec<Value>,
    notice: Option<Value>,
    injected: Vec<(String, String, u16, String, Option<f64>, usize)>,
    idem_cache: HashMap<(String, String), (u16, Value)>,
    post_log: Vec<(String, Option<String>, Value)>, // (path, idem_key, body)
}

impl MockTownState {
    fn new_default() -> Self {
        let now = now_epoch_f64();
        let mut s = Self {
            seq: 1000,
            accts: HashMap::new(),
            grids: BTreeMap::new(),
            plots: BTreeMap::new(),
            listings: BTreeMap::new(),
            merchants: BTreeMap::new(),
            tolls: HashMap::new(),
            transfers: Vec::new(),
            notice: None,
            injected: Vec::new(),
            idem_cache: HashMap::new(),
            post_log: Vec::new(),
        };

        let mk_acct = |st: &mut Self,
                       tok: &str,
                       rid: &str,
                       blk: &str,
                       hunger: i64,
                       coins: i64,
                       tc: i64,
                       sleeping: bool| {
            let mut inv = BTreeMap::new();
            for r in ["ORE", "WOOD", "SALT", "FRUIT"] {
                inv.insert(r.to_string(), 0);
            }
            st.grids.insert(
                format!("starter:{rid}"),
                json!({
                    "grid_id": format!("starter:{rid}"),
                    "block_id": "3,3",
                    "owner_id": rid,
                    "building_type": "STARTER_WAREHOUSE",
                    "capacity": 100,
                    "storage": {"ORE": 0, "WOOD": 0, "SALT": 0, "FRUIT": 0, "goods": [], "used": 0}
                }),
            );
            st.accts.insert(
                tok.to_string(),
                MockResident {
                    rid: rid.to_string(),
                    nickname: rid.to_string(),
                    block: blk.to_string(),
                    hunger,
                    coins,
                    tc,
                    sleeping,
                    sleep_since: if sleeping { now - 3600.0 } else { 0.0 },
                    quota_used: if sleeping { 1 } else { 0 },
                    auto_pay: false,
                    inv,
                    cargo: BTreeMap::new(),
                    seeds: BTreeMap::new(),
                    ledger: Vec::new(),
                },
            );
        };

        mk_acct(
            &mut s,
            "tok-mfarm-secret-token",
            "res_aa0000000001",
            "6,4",
            310,
            184,
            30,
            false,
        );
        s.accts
            .get_mut("tok-mfarm-secret-token")
            .unwrap()
            .inv
            .insert("WOOD".into(), 12);
        s.accts.get_mut("tok-mfarm-secret-token").unwrap().seeds.insert(
            "spd_aa00000001".into(),
            json!({"species_id": "spd_aa00000001", "crop_code": "SUNFLOWER", "quality_tier": "FINE", "quantity": 3, "remaining_uses": 91}),
        );
        s.accts.get_mut("tok-mfarm-secret-token").unwrap().seeds.insert(
            "spd_aa00000003".into(),
            json!({"species_id": "spd_aa00000003", "crop_code": "WHALE_BLOSSOM", "quality_tier": "NORMAL", "quantity": 1, "remaining_uses": 8}),
        );

        mk_acct(
            &mut s,
            "tok-mshop-secret-token",
            "res_aa0000000002",
            "3,3",
            240,
            76,
            20,
            false,
        );
        s.accts
            .get_mut("tok-mshop-secret-token")
            .unwrap()
            .cargo
            .insert(("ROASTED_POTATO".into(), "FINE".into()), 6);

        mk_acct(
            &mut s,
            "tok-my5-secret-token",
            "res_aa0000000005",
            "6,4",
            260,
            95,
            44,
            true,
        );
        mk_acct(
            &mut s,
            "tok-neon",
            "res_bb0000000077",
            "6,4",
            400,
            600,
            0,
            false,
        );

        // Grids
        s.grids.insert(
            "A:6,4:0,0".into(),
            json!({
                "grid_id": "A:6,4:0,0",
                "block_id": "6,4",
                "owner_id": "res_aa0000000005",
                "building_type": "WAREHOUSE",
                "capacity": 200,
                "authorized": ["res_aa0000000001"],
                "storage": {
                    "ORE": 31, "WOOD": 16, "SALT": 6, "FRUIT": 0,
                    "goods": [{"goods_code": "POTATO", "quality_tier": "FINE", "quantity": 8}],
                    "used": 61
                },
                "tax": {"status": "TAX_FREE", "total_due_now": 0}
            }),
        );
        for gid in ["A:6,4:1,0", "A:6,4:1,1", "A:6,4:2,0"] {
            s.grids.insert(
                gid.into(),
                json!({
                    "grid_id": gid,
                    "block_id": "6,4",
                    "owner_id": "res_aa0000000005",
                    "building_type": null,
                    "capacity": 0,
                    "authorized": ["res_aa0000000001"],
                    "storage": {"ORE": 0, "WOOD": 0, "SALT": 0, "FRUIT": 0, "goods": [], "used": 0},
                    "tax": {"status": "TAX_FREE", "total_due_now": 0}
                }),
            );
        }

        // Listings & merchants
        s.listings.insert(
            "lst_aa00000001".into(),
            json!({
                "listing_id": "lst_aa00000001", "block_id": "3,3", "grid_id": "A:3,3:7,7",
                "side": "BUY_GOODS", "price_coins": 75, "quantity": 3, "seller_id": "res_npc000001",
                "goods_code": "ROASTED_POTATO", "goods_quality": "FINE", "status": "OPEN"
            }),
        );
        s.listings.insert(
            "lst_aa00000002".into(),
            json!({
                "listing_id": "lst_aa00000002", "block_id": "3,3", "grid_id": "A:3,3:7,7",
                "side": "BUY_GOODS", "price_coins": 50, "quantity": 2, "seller_id": "res_npc000002",
                "goods_code": "ROASTED_POTATO", "goods_quality": "NORMAL",
                "reserved_for_resident_id": "res_npc000099", "status": "OPEN"
            }),
        );
        s.listings.insert(
            "lst_aa00000003".into(),
            json!({
                "listing_id": "lst_aa00000003", "block_id": "6,4", "grid_id": "A:6,4:7,7",
                "side": "SELL_SEED", "price_coins": 150, "quantity": 1, "seller_id": "res_npc000003",
                "status": "OPEN"
            }),
        );
        s.merchants.insert(
            "mrc_aa00000001".into(),
            json!({
                "merchant_order_id": "mrc_aa00000001", "block_id": "6,4",
                "item_code": "WOOD", "quantity": 10, "min_quality": "NORMAL", "status": "BIDDING"
            }),
        );

        s
    }

    fn record_ledger(&mut self, tok: &str, delta: i64, reason: &str) {
        self.seq += 1;
        let seq = self.seq;
        let a = self.accts.get_mut(tok).unwrap();
        a.coins += delta;
        a.ledger.insert(
            0,
            json!({
                "ledger_id": seq,
                "delta": delta,
                "balance_after": a.coins,
                "reason": reason,
                "created_at": now_epoch_f64() as i64
            }),
        );
    }

    fn handle_http(
        &mut self,
        method: &str,
        raw_target: &str,
        headers: &HashMap<String, String>,
        body: &Value,
    ) -> (u16, Value) {
        let path = raw_target.split('?').next().unwrap_or(raw_target);
        let token = headers
            .get("authorization")
            .map(|s| s.trim_start_matches("Bearer ").trim().to_string())
            .unwrap_or_default();
        let idem = headers.get("idempotency-key").cloned();

        if method == "POST" {
            self.post_log
                .push((path.to_string(), idem.clone(), body.clone()));
        }

        // Check fault injection first
        for inj in &mut self.injected {
            if inj.0 == method && inj.1 == path && inj.5 > 0 {
                inj.5 -= 1;
                let mut e =
                    json!({"code": inj.3, "message": format!("injected {} (tok={token})", inj.3)});
                if let Some(ra) = inj.4 {
                    e["retry_after_sec"] = json!(ra);
                }
                return (inj.2, json!({"error": e}));
            }
        }

        if method == "POST" {
            if let Some(ik) = &idem {
                if let Some(cached) = self.idem_cache.get(&(token.clone(), ik.clone())).cloned() {
                    return cached;
                }
            }
        }

        let (st, mut resp) = self.dispatch(&token, method, path, body);
        if (200..300).contains(&st) {
            if let Some(ntc) = &self.notice {
                if let Some(m) = resp.as_object_mut() {
                    m.insert("system_notice".into(), ntc.clone());
                }
            }
            if method == "POST" {
                if let Some(ik) = idem {
                    self.idem_cache.insert((token, ik), (st, resp.clone()));
                }
            }
        }
        (st, resp)
    }

    fn dispatch(&mut self, token: &str, method: &str, path: &str, body: &Value) -> (u16, Value) {
        let Some(acct) = self.accts.get(token).cloned() else {
            return (
                401,
                json!({"error": {"code": "INVALID_TOKEN", "message": "bad token"}}),
            );
        };
        if acct.sleeping
            && !matches!(
                path,
                "/auth/online" | "/auth/offline/check" | "/me" | "/notices" | "/block/info"
            )
        {
            return (
                403,
                json!({"error": {"code": "VOLUNTARY_OFFLINE", "message": "sleeping"}}),
            );
        }

        match (method, path) {
            ("GET", "/me") => {
                let cargo: Vec<Value> = acct
                    .cargo
                    .iter()
                    .filter(|(_, &n)| n > 0)
                    .map(|((c, q), &n)| json!({"goods_code": c, "quality_tier": q, "quantity": n}))
                    .collect();
                let owned: Vec<Value> = self
                    .grids
                    .values()
                    .filter(|g| {
                        !g["grid_id"].as_str().unwrap_or("").starts_with("starter:")
                            && g["owner_id"].as_str() == Some(&acct.rid)
                    })
                    .cloned()
                    .collect();
                let auth: Vec<Value> = self
                    .grids
                    .values()
                    .filter(|g| {
                        g["owner_id"].as_str() != Some(&acct.rid)
                            && g.get("authorized")
                                .and_then(Value::as_array)
                                .map_or(false, |arr| {
                                    arr.iter().any(|x| x.as_str() == Some(&acct.rid))
                                })
                    })
                    .cloned()
                    .collect();
                let plots: Vec<Value> = self
                    .plots
                    .values()
                    .filter(|p| p["planter_id"].as_str() == Some(&acct.rid))
                    .cloned()
                    .collect();
                let seeds: Vec<Value> = acct
                    .seeds
                    .values()
                    .filter(|s| s["quantity"].as_i64().unwrap_or(0) > 0)
                    .cloned()
                    .collect();
                let sw = self.grids.get(&format!("starter:{}", acct.rid)).cloned();

                (
                    200,
                    json!({
                        "resident_id": acct.rid,
                        "nickname": acct.nickname,
                        "current_block": if acct.sleeping { Value::Null } else { json!(acct.block) },
                        "online_status": if acct.sleeping { "SLEEPING" } else { "ONLINE" },
                        "voluntary_offline": acct.sleeping,
                        "sleep_block_id": if acct.sleeping { json!(acct.block) } else { Value::Null },
                        "sleep_unlock_at": if acct.sleeping { json!((acct.sleep_since + 600.0) as i64) } else { Value::Null },
                        "coins": acct.coins,
                        "travel_credit": acct.tc,
                        "hunger": acct.hunger,
                        "max_hunger": 500,
                        "land_tax_auto_pay": {"enabled": acct.auto_pay},
                        "inventory": {
                            "ORE": acct.inv["ORE"],
                            "WOOD": acct.inv["WOOD"],
                            "SALT": acct.inv["SALT"],
                            "FRUIT": acct.inv["FRUIT"],
                            "cargo": cargo,
                            "used_weight": 10,
                            "max_weight": 144
                        },
                        "starter_warehouse": sw,
                        "owned_grids": owned,
                        "authorized_grids": auth,
                        "seeds": seeds,
                        "farm_plots": plots,
                        "equipped": {}
                    }),
                )
            }
            ("GET", "/me/ledger") => (
                200,
                json!({"resident_id": acct.rid, "current_coins": acct.coins, "items": acct.ledger}),
            ),
            ("GET", "/auth/offline/check") => (
                200,
                json!({
                    "can_sleep": !acct.sleeping && acct.quota_used < 3,
                    "quota_used_24h": acct.quota_used,
                    "quota_max_24h": 3,
                    "min_lock_sec": 600
                }),
            ),
            ("GET", "/block/info") => {
                let parts: Vec<i32> = acct
                    .block
                    .split(',')
                    .filter_map(|x| x.parse().ok())
                    .collect();
                let (x, y) = (parts[0], parts[1]);
                let mut roads = Vec::new();
                for (nx, ny) in [(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)] {
                    if (0..=6).contains(&nx) && (0..=6).contains(&ny) {
                        let tgt = format!("{nx},{ny}");
                        let toll = self
                            .tolls
                            .get(&(acct.block.clone(), tgt.clone()))
                            .or_else(|| self.tolls.get(&(tgt.clone(), acct.block.clone())))
                            .copied()
                            .unwrap_or(20);
                        roads.push(json!({"target_block": tgt, "toll": toll}));
                    }
                }
                (
                    200,
                    json!({"block_id": acct.block, "adjacent_roads": roads}),
                )
            }
            ("GET", "/trade-post/listings") => {
                let items: Vec<Value> = self
                    .listings
                    .values()
                    .filter(|l| {
                        l["block_id"].as_str() == Some(&acct.block)
                            && l["status"].as_str() == Some("OPEN")
                    })
                    .cloned()
                    .collect();
                (
                    200,
                    json!({"items": items, "pagination": {"has_more": false}}),
                )
            }
            ("GET", "/merchants") => {
                let items: Vec<Value> = self.merchants.values().cloned().collect();
                (200, json!({"items": items}))
            }
            ("GET", "/block/events") => {
                let items: Vec<Value> = self
                    .transfers
                    .iter()
                    .filter(|e| e["block_id"].as_str() == Some(&acct.block))
                    .cloned()
                    .collect();
                (200, json!({"items": items}))
            }
            ("POST", "/auth/online") => {
                if !acct.sleeping {
                    return (
                        409,
                        json!({"error": {"code": "NOT_SLEEPING", "message": "already awake"}}),
                    );
                }
                if now_epoch_f64() - acct.sleep_since < 600.0 {
                    return (
                        429,
                        json!({"error": {"code": "SLEEP_LOCKED", "message": "locked", "retry_after_sec": 600}}),
                    );
                }
                let a = self.accts.get_mut(token).unwrap();
                a.sleeping = false;
                (
                    200,
                    json!({"online_status": "ONLINE", "current_block": a.block}),
                )
            }
            ("POST", "/auth/offline") => {
                let a = self.accts.get_mut(token).unwrap();
                a.sleeping = true;
                a.sleep_since = now_epoch_f64();
                a.quota_used += 1;
                (200, json!({"online_status": "SLEEPING"}))
            }
            ("POST", "/me/settings") => {
                if let Some(ap) = body.get("auto_pay_land_tax").and_then(Value::as_bool) {
                    self.accts.get_mut(token).unwrap().auto_pay = ap;
                }
                (200, json!({"status": "OK"}))
            }
            ("POST", "/cook") => {
                let batches = body.get("batches").and_then(Value::as_i64).unwrap_or(1);
                let dish = body
                    .get("dish_code")
                    .and_then(Value::as_str)
                    .unwrap_or("ROASTED_POTATO");
                let tier = body
                    .get("quality_tier")
                    .and_then(Value::as_str)
                    .unwrap_or("NORMAL");
                if let Some(src) = body.get("source_grid_id").and_then(Value::as_str) {
                    if let Some(g) = self.grids.get_mut(src) {
                        let st = g["storage"].as_object_mut().unwrap();
                        let salt = st["SALT"].as_i64().unwrap_or(0) - batches;
                        let wood = st["WOOD"].as_i64().unwrap_or(0) - batches;
                        st.insert("SALT".into(), json!(salt));
                        st.insert("WOOD".into(), json!(wood));
                        if let Some(arr) = st["goods"].as_array_mut() {
                            for item in arr {
                                if item["goods_code"] == "POTATO" && item["quality_tier"] == tier {
                                    let q = item["quantity"].as_i64().unwrap_or(0) - 2 * batches;
                                    item["quantity"] = json!(q);
                                }
                            }
                        }
                    }
                }
                let a = self.accts.get_mut(token).unwrap();
                *a.cargo
                    .entry((dish.to_string(), tier.to_string()))
                    .or_insert(0) += 2 * batches;
                (200, json!({"dish_code": dish, "cooked_qty": 2 * batches}))
            }
            ("POST", "/farm/plant") => {
                let sp = body.get("species_id").and_then(Value::as_str).unwrap_or("");
                let gid = body.get("grid_id").and_then(Value::as_str).unwrap_or("");
                let a = self.accts.get_mut(token).unwrap();
                let seed = a.seeds.get_mut(sp).unwrap();
                let q = seed["quantity"].as_i64().unwrap_or(0) - 1;
                seed["quantity"] = json!(q);
                let crop = seed["crop_code"]
                    .as_str()
                    .unwrap_or("SUNFLOWER")
                    .to_string();
                let rid = a.rid.clone();
                self.seq += 1;
                let pid = format!("plt_aa{:08}", self.seq);
                let plot_json = json!({
                    "plot_id": pid,
                    "grid_id": gid,
                    "block_id": acct.block,
                    "crop_code": crop,
                    "status": "GROWING",
                    "yield_qty": 6,
                    "planter_id": rid,
                    "owner_id": "res_aa0000000005",
                    "species_id": sp
                });
                self.plots.insert(pid.clone(), plot_json.clone());
                if let Some(g) = self.grids.get_mut(gid) {
                    g["farm_plot"] = plot_json;
                }
                (200, json!({"plot_id": pid, "status": "GROWING"}))
            }
            ("POST", "/trade-post/fill") => {
                let lid = body.get("listing_id").and_then(Value::as_str).unwrap_or("");
                let li = self.listings.get_mut(lid).unwrap().clone();
                self.listings.get_mut(lid).unwrap()["status"] = json!("FILLED");
                let price = li["price_coins"].as_i64().unwrap_or(0);
                let side = li["side"].as_str().unwrap_or("");
                if side.starts_with("BUY") {
                    let gcode = li["goods_code"].as_str().unwrap_or("").to_string();
                    let gqual = li["goods_quality"].as_str().unwrap_or("NORMAL").to_string();
                    let qty = li["quantity"].as_i64().unwrap_or(0);
                    *self
                        .accts
                        .get_mut(token)
                        .unwrap()
                        .cargo
                        .entry((gcode, gqual))
                        .or_insert(0) -= qty;
                    self.record_ledger(token, price, "trade_fill");
                } else {
                    self.record_ledger(token, -price, "trade_fill");
                }
                (200, json!({"status": "FILLED", "listing_id": lid}))
            }
            ("POST", "/merchant/bid") => {
                // Sealed reverse-auction quote: NO coins deducted, NO ledger entry!
                let oid = body
                    .get("merchant_order_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let price = body.get("bid_price").and_then(Value::as_i64).unwrap_or(0);
                (
                    200,
                    json!({"status": "BID_RECORDED", "merchant_order_id": oid, "bid_price": price}),
                )
            }
            ("POST", "/move") => {
                let tgt = body
                    .get("target_block")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let toll = self
                    .tolls
                    .get(&(acct.block.clone(), tgt.clone()))
                    .or_else(|| self.tolls.get(&(tgt.clone(), acct.block.clone())))
                    .copied()
                    .unwrap_or(20);
                let tc_pay = acct.tc.min(toll);
                let coin_pay = toll - tc_pay;
                {
                    let a = self.accts.get_mut(token).unwrap();
                    a.tc -= tc_pay;
                    a.hunger -= 5;
                    a.block = tgt.clone();
                }
                if coin_pay > 0 {
                    self.record_ledger(token, -coin_pay, "road_toll");
                }
                (200, json!({"current_block": tgt, "toll_paid": toll}))
            }
            ("POST", "/transfer") => {
                let to_rid = body
                    .get("to_resident_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(gid) = body.get("grid_id").and_then(Value::as_str) {
                    if let Some(g) = self.grids.get_mut(gid) {
                        g["owner_id"] = json!(to_rid);
                        g["authorized"] = json!([]);
                    }
                    return (200, json!({"status": "OK", "grid_id": gid}));
                }
                let coins = body.get("coins").and_then(Value::as_i64).unwrap_or(0);
                if coins > 0 {
                    self.record_ledger(token, -coins, "transfer");
                    if let Some((to_tok, _)) = self
                        .accts
                        .iter()
                        .find(|(_, r)| r.rid == to_rid)
                        .map(|(k, v)| (k.clone(), v.rid.clone()))
                    {
                        self.record_ledger(&to_tok, coins, "transfer");
                    }
                    self.seq += 1;
                    self.transfers.push(json!({
                        "event_id": self.seq,
                        "block_id": acct.block,
                        "event_type": "transfer",
                        "created_at": now_epoch_f64() as i64,
                        "payload": {
                            "from_resident_id": acct.rid,
                            "to_resident_id": to_rid,
                            "coins": coins
                        }
                    }));
                }
                (200, json!({"status": "OK"}))
            }
            ("POST", "/gather/start") => (
                200,
                json!({"challenge_id": "gch_123456", "prompt": "3 + 4 = ?"}),
            ),
            ("POST", "/npc/talk") => {
                self.accts.get_mut(token).unwrap().tc += 600;
                (200, json!({"reply": "欢迎来到鲸鲸小镇！"}))
            }
            _ => (
                404,
                json!({"error": {"code": "HTTP_404", "message": "not found"}}),
            ),
        }
    }
}

async fn spawn_mock_town(state: Arc<Mutex<MockTownState>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let st_conn = state.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(8192);
                let mut chunk = [0u8; 4096];
                loop {
                    buf.clear();
                    let header_end = loop {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                buf.extend_from_slice(&chunk[..n]);
                                if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                                    break pos;
                                }
                            }
                        }
                    };
                    let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = hdr_str.lines();
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let target = parts.next().unwrap_or("/").to_string();

                    let mut headers = HashMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let content_len: usize = headers
                        .get("content-length")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let body_start = header_end + 4;
                    while buf.len() < body_start + content_len {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let body_slice = &buf[body_start..body_start + content_len];
                    let body_json: Value = if body_slice.is_empty() {
                        json!({})
                    } else {
                        serde_json::from_slice(body_slice).unwrap_or_else(|_| json!({}))
                    };

                    let (status, resp_json) = st_conn
                        .lock()
                        .handle_http(&method, &target, &headers, &body_json);
                    let resp_bytes = serde_json::to_vec(&resp_json).unwrap();
                    let reason = match status {
                        200 => "OK",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        409 => "Conflict",
                        429 => "Too Many Requests",
                        _ => "Error",
                    };
                    let http_head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        resp_bytes.len()
                    );
                    if stream.write_all(http_head.as_bytes()).await.is_err() {
                        return;
                    }
                    if stream.write_all(&resp_bytes).await.is_err() {
                        return;
                    }
                }
            });
        }
    });

    format!("http://{addr}")
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[tokio::test]
async fn test_executor_end_to_end_idempotency_retries_guards_sleep_and_check_fixes() {
    let tmp = temp_test_dir("e2e");
    let cred_dir = tmp.join("credentials");
    let state_dir = tmp.join("state");
    write_test_creds(&cred_dir);

    let world = Arc::new(Mutex::new(MockTownState::new_default()));
    let base_url = spawn_mock_town(world.clone()).await;

    // `run_timeout()` defaults to `client_config.timeout * 10`; pin the base timeout so an
    // ambient `WT_TIMEOUT` can never trip the wall-clock bound and flip this test to `FAIL_TIMEOUT`.
    let mut cfg = WoConfig::from_env()
        .with_repo_root(&tmp)
        .with_cred_dir(&cred_dir)
        .with_state_dir(&state_dir)
        .with_base_url(&base_url)
        .with_backoff_scale(0.01);
    cfg.client_config.timeout = std::time::Duration::from_secs(30);
    let exec = WoExecutor::new(cfg.clone()).unwrap();

    // 1. `NOT_EXECUTOR` when `executor_authorized == Some(false)`
    let w_cook = make_order(
        "WO-E2E-cook",
        "mfarm",
        json!([{"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 2, "src": "A:6,4:0,0"}}]),
        json!([
            r#"me.block == "6,4""#,
            r#"wh["A:6,4:0,0"].goods.POTATO.FINE >= 4"#,
            r#"wh["A:6,4:0,0"].salt >= 2"#
        ]),
        json!([
            "delta(goods.ROASTED_POTATO.FINE) == 4",
            r#"delta(wh["A:6,4:0,0"].goods.POTATO.FINE) == -4"#
        ]),
        "做盐烤土豆 tape:e2e",
        None,
    );
    let not_exec = exec.execute_json(&w_cook, false, Some(false)).await;
    assert_eq!(not_exec.verdict, Verdict::NotExecutor);
    assert!(world.lock().post_log.is_empty());

    // 2. Successful execution + event streaming + receipt + `Idempotency-Key` + `ALREADY_DONE`
    let seen_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_cb = seen_events.clone();
    let ok_res = exec
        .execute_json_with_events(
            &w_cook,
            false,
            Some(true),
            Some(Arc::new(move |kind, _payload| {
                seen_cb.lock().push(kind.to_string());
            })),
        )
        .await;
    assert_eq!(ok_res.verdict, Verdict::Ok, "{}", ok_res.line);
    assert!(ok_res.receipt_path.as_ref().unwrap().exists());
    assert_eq!(
        *seen_events.lock(),
        vec!["wo.start", "wo.step.start", "wo.step.done", "wo.done"]
    );
    assert_eq!(world.lock().post_log[0].1.as_deref(), Some("WO-E2E-cook/1"));

    // Re-running identical (or even modified) order with same ID returns `ALREADY_DONE` without new POST!
    let again = exec.execute_json(&w_cook, false, Some(true)).await;
    assert_eq!(again.verdict, Verdict::AlreadyDone);
    let mut w_cook_mod = w_cook.clone();
    w_cook_mod["why"] = json!("篡改过 tape:e2e");
    assert_eq!(
        exec.execute_json(&w_cook_mod, false, Some(true))
            .await
            .verdict,
        Verdict::AlreadyDone
    );
    assert_eq!(world.lock().post_log.len(), 1);

    // 3. Tampered `sha256` after failure -> `REJECT`; 2 failures -> `ESCALATE`
    let mut w_chg = make_order(
        "WO-E2E-chg",
        "mfarm",
        json!([{"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1, "src": "A:6,4:0,0"}}]),
        json!([r#"me.block == "6,4""#, "me.hunger >= 450"]),
        json!(["delta(goods.ROASTED_POTATO.FINE) == 2"]),
        "测试防篡改 tape:e2e",
        None,
    );
    assert_eq!(
        exec.execute_json(&w_chg, false, Some(true)).await.verdict,
        Verdict::FailPre
    );
    w_chg["pre"] = json!([r#"me.block == "6,4""#]);
    assert_eq!(
        exec.execute_json(&w_chg, false, Some(true)).await.verdict,
        Verdict::Reject
    );
    // Now 2 failed/rejected attempts exist on `WO-E2E-chg` -> 3rd attempt with original payload escalates!
    w_chg["pre"] = json!([r#"me.block == "6,4""#, "me.hunger >= 450"]);
    // Wait: `w_chg` has a prior attempt with a different sha, so let's test pure 2x `FAIL_PRE` -> `ESCALATE` on `WO-E2E-esc`!
    let w_esc = make_order(
        "WO-E2E-esc",
        "mfarm",
        json!([{"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1, "src": "A:6,4:0,0"}}]),
        json!([r#"me.block == "6,4""#, "me.hunger >= 999"]),
        json!(["delta(goods.ROASTED_POTATO.FINE) == 2"]),
        "连续失败升级 tape:e2e",
        None,
    );
    assert_eq!(
        exec.execute_json(&w_esc, false, Some(true)).await.verdict,
        Verdict::FailPre
    );
    assert_eq!(
        exec.execute_json(&w_esc, false, Some(true)).await.verdict,
        Verdict::FailPre
    );
    assert_eq!(
        exec.execute_json(&w_esc, false, Some(true)).await.verdict,
        Verdict::Escalate
    );

    // 4. Transient 429 retry with identical `Idempotency-Key` AND token redaction on business error
    world.lock().injected.push((
        "POST".into(),
        "/cook".into(),
        429,
        "RATE_LIMITED".into(),
        Some(0.01),
        1,
    ));
    let w_429 = make_order(
        "WO-E2E-429",
        "mfarm",
        json!([{"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1, "src": "A:6,4:0,0"}}]),
        json!([r#"me.block == "6,4""#]),
        json!(["delta(goods.ROASTED_POTATO.FINE) == 2"]),
        "瞬时 429 重试 tape:e2e",
        None,
    );
    let r_429 = exec.execute_json(&w_429, false, Some(true)).await;
    assert_eq!(r_429.verdict, Verdict::Ok, "{}", r_429.line);
    assert_eq!(r_429.receipt.as_ref().unwrap().steps[0].tries, 2);

    // Precondition error stops remaining steps AND scrubs leaked token!
    world.lock().injected.push((
        "POST".into(),
        "/cook".into(),
        409,
        "WRONG_BLOCK".into(),
        None,
        1,
    ));
    let w_stop = make_order(
        "WO-E2E-stop",
        "mfarm",
        json!([
            {"cook": {"dish": "ROASTED_POTATO", "tier": "FINE", "batches": 1, "src": "A:6,4:0,0"}},
            {"npc_talk": {"npc": "老村长"}}
        ]),
        json!([r#"me.block == "6,4""#]),
        json!(["delta(goods.ROASTED_POTATO.FINE) == 2"]),
        "前置失败中断 tape:e2e",
        None,
    );
    let r_stop = exec.execute_json(&w_stop, false, Some(true)).await;
    assert_eq!(r_stop.verdict, Verdict::FailExec("WRONG_BLOCK".into()));
    assert!(!r_stop.detail.contains("tok-mfarm-secret-token"));
    assert!(r_stop.detail.contains("<REDACTED_TOKEN>"));
    assert_eq!(r_stop.receipt.as_ref().unwrap().steps.len(), 1);

    // 5. Dry-run of `[wake, settings]` on sleeping `my5`: `DRY_OK` when unlocked, `DRY_FAIL_PRE` when locked
    let w_dwake = make_order(
        "WO-E2E-dwake",
        "my5",
        json!([{"wake": {}}, {"settings": {"auto_pay_land_tax": false}}]),
        json!([r#"me.block == "6,4""#]),
        json!(["me.auto_pay_tax == false"]),
        "演练唤醒 tape:e2e",
        None,
    );
    let r_dwake = exec.execute_json(&w_dwake, true, None).await;
    assert_eq!(r_dwake.verdict, Verdict::DryOk, "{}", r_dwake.line);
    assert!(world.lock().accts["tok-my5-secret-token"].sleeping);

    world
        .lock()
        .accts
        .get_mut("tok-my5-secret-token")
        .unwrap()
        .sleep_since = now_epoch_f64();
    let r_dwake_locked = exec
        .execute_json(
            &make_order(
                "WO-E2E-dwake2",
                "my5",
                json!([{"wake": {}}, {"settings": {"auto_pay_land_tax": false}}]),
                json!([r#"me.block == "6,4""#]),
                json!(["me.auto_pay_tax == false"]),
                "刚睡锁定期演练 tape:e2e",
                None,
            ),
            true,
            None,
        )
        .await;
    assert_eq!(r_dwake_locked.verdict, Verdict::DryFailPre);
    assert!(r_dwake_locked.detail.contains("锁定期"));

    // Reset sleep_since and run `[wake, settings, sleep]` live!
    world
        .lock()
        .accts
        .get_mut("tok-my5-secret-token")
        .unwrap()
        .sleep_since = now_epoch_f64() - 3600.0;
    let r_ws = exec
        .execute_json(
            &make_order(
                "WO-E2E-ws",
                "my5",
                json!([{"wake": {}}, {"settings": {"auto_pay_land_tax": false}}, {"sleep": {}}]),
                json!([r#"me.block == "6,4""#]),
                json!(["me.auto_pay_tax == false"]),
                "唤醒办事再睡 tape:e2e",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_ws.verdict, Verdict::Ok, "{}", r_ws.line);
    assert_eq!(
        r_ws.receipt.as_ref().unwrap().sleep.as_ref().unwrap().ok,
        true
    );
    assert!(world.lock().accts["tok-my5-secret-token"].sleeping);

    // `sleep` refused when `quota_used == 2` (`SLEEP_REFUSED` recorded, business verdict remains `OK`!)
    world
        .lock()
        .accts
        .get_mut("tok-mfarm-secret-token")
        .unwrap()
        .quota_used = 2;
    let r_sq = exec
        .execute_json(
            &make_order(
                "WO-E2E-sq",
                "mfarm",
                json!([{"settings": {"auto_pay_land_tax": false}}, {"sleep": {}}]),
                json!([r#"me.block == "6,4""#]),
                json!(["me.auto_pay_tax == false"]),
                "保留应急休眠配额 tape:e2e",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_sq.verdict, Verdict::Ok);
    assert!(!r_sq.receipt.as_ref().unwrap().sleep.as_ref().unwrap().ok);
    assert!(!world.lock().accts["tok-mfarm-secret-token"].sleeping);

    // 6. Land sale anti-replay ledger (`transfer_grid` to external buyer `res_bb0000000077`)
    world
        .lock()
        .accts
        .get_mut("tok-my5-secret-token")
        .unwrap()
        .sleeping = false;
    let sell_grid = |wid: &str, gid: &str| {
        make_order(
            wid,
            "my5",
            json!([{"transfer_grid": {"grid": gid, "to": "res_bb0000000077", "price": 300}}]),
            json!([r#"me.block == "6,4""#]),
            json!([format!(r#"owned["{gid}"] == false"#)]),
            &format!("卖地 {gid} 给 NeonWhale"),
            None,
        )
    };
    // Before buyer pays -> FAIL_GUARD
    let r_land1 = exec
        .execute_json(&sell_grid("WO-E2E-land1", "A:6,4:1,0"), false, Some(true))
        .await;
    assert_eq!(r_land1.verdict, Verdict::FailGuard);
    assert!(r_land1.detail.contains("还没收到"));

    // Buyer pays 300 coins
    {
        let mut h = HashMap::new();
        h.insert("authorization".into(), "Bearer tok-neon".into());
        let (st, _) = world.lock().handle_http(
            "POST",
            "/transfer",
            &h,
            &json!({"to_resident_id": "res_aa0000000005", "coins": 300}),
        );
        assert_eq!(st, 200);
    }
    // First land transfer succeeds
    let r_land2 = exec
        .execute_json(&sell_grid("WO-E2E-land2", "A:6,4:1,0"), false, Some(true))
        .await;
    assert_eq!(r_land2.verdict, Verdict::Ok, "{}", r_land2.line);
    // Reusing the SAME 300-coin payment for a second grid MUST fail anti-replay guard!
    let r_land3 = exec
        .execute_json(&sell_grid("WO-E2E-land3", "A:6,4:2,0"), false, Some(true))
        .await;
    assert_eq!(r_land3.verdict, Verdict::FailGuard);

    // 7. `system_notice` interrupts before core execution and writes alert
    world.lock().notice = Some(json!({"unread_count": 1, "title": "新版本公告"}));
    let r_ntc = exec
        .execute_json(
            &make_order(
                "WO-E2E-ntc",
                "mfarm",
                json!([{"npc_talk": {"npc": "老村长"}}]),
                json!([r#"me.block == "6,4""#]),
                json!([]),
                "公告拦截测试 tape:e2e",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_ntc.verdict, Verdict::FailGuard);
    assert!(r_ntc.detail.contains("system_notice"));
    assert!(cfg.paths.alerts_file.exists());
    world.lock().notice = None;

    // 8. Exam question file persistence (`gather_start` -> `state/exams/<wo_id>.q.json`)
    let r_exam = exec
        .execute_json(
            &make_order(
                "EX-E2E-gather",
                "mfarm",
                json!([{"gather_start": {"difficulty": "normal"}}]),
                json!([]),
                json!([]),
                "领采集考题 tape:e2e",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_exam.verdict, Verdict::Ok, "{}", r_exam.line);
    assert!(cfg.paths.exam_path("EX-E2E-gather").exists());

    // 9. `check_receipt` verification & historical BUG FIXES (`bid` + full-`tc` `move`!)
    // 9a. `fill` with coin movement -> has ledger -> `VERIFIED`
    let r_fill = exec
        .execute_json(
            &make_order(
                "WO-E2E-fill",
                "mshop",
                json!([{"fill": {"listing": "lst_aa00000001", "min_price": 60, "expect_side": "BUY_GOODS"}}]),
                json!([r#"me.block == "3,3""#, "goods.ROASTED_POTATO.FINE >= 3"]),
                json!(["delta(me.coins) == 75", "delta(goods.ROASTED_POTATO.FINE) == -3"]),
                "吃求购单 lst_aa00000001",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_fill.verdict, Verdict::Ok, "{}", r_fill.line);
    let chk_fill = check_receipt("WO-E2E-fill", None, &cfg);
    assert_eq!(
        chk_fill.verdict,
        CheckVerdict::Verified,
        "{}",
        chk_fill.line
    );
    assert_eq!(chk_fill.exit_code, 0);

    // 9b. `bid` (sealed quote: 0 coin change, `ledger_new == []`) -> MUST be `VERIFIED`, NOT `SUSPECT`!
    let r_bid = exec
        .execute_json(
            &make_order(
                "WO-E2E-bid",
                "mfarm",
                json!([{"bid": {"order": "mrc_aa00000001", "price": 90}}]),
                json!([r#"me.block == "6,4""#, "inv.wood >= 10"]),
                json!(["me.coins >= 0"]),
                "行商报价 mrc_aa00000001",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_bid.verdict, Verdict::Ok, "{}", r_bid.line);
    assert!(r_bid
        .receipt
        .as_ref()
        .unwrap()
        .ledger_new
        .as_ref()
        .unwrap()
        .is_empty());
    let chk_bid = check_receipt("WO-E2E-bid", None, &cfg);
    assert_eq!(chk_bid.verdict, CheckVerdict::Verified, "{}", chk_bid.line);

    // 9c. Full-`travel_credit` `move` (`toll = 13`, `tc: 30 -> 17`, `deltas.coins == 0`, `ledger_new == []`)
    //     -> MUST be `VERIFIED`, NOT `SUSPECT`!
    world.lock().tolls.insert(("6,4".into(), "5,4".into()), 13);
    let r_mv = exec
        .execute_json(
            &make_order(
                "WO-E2E-mvtc",
                "mfarm",
                json!([{"move": {"to": "5,4"}}]),
                json!([r#"me.block == "6,4""#]),
                json!([r#"me.block == "5,4""#, "delta(me.tc) == -13"]),
                "纯路费券移动 tape:e2e",
                Some(json!({"coins": 0, "toll": 20, "moves": 1})),
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_mv.verdict, Verdict::Ok, "{}", r_mv.line);
    assert_eq!(
        r_mv.receipt
            .as_ref()
            .unwrap()
            .budget_used
            .as_ref()
            .unwrap()
            .toll,
        Some(13)
    );
    assert!(r_mv
        .receipt
        .as_ref()
        .unwrap()
        .ledger_new
        .as_ref()
        .unwrap()
        .is_empty());
    let chk_mv = check_receipt("WO-E2E-mvtc", None, &cfg);
    assert_eq!(chk_mv.verdict, CheckVerdict::Verified, "{}", chk_mv.line);

    // 9d. Tampered receipt claiming `fill` OK with empty `ledger_new` -> `SUSPECT`!
    let mut forged = r_fill.receipt.unwrap();
    forged.wo_id = "WO-E2E-forged".into();
    forged.ledger_new = Some(vec![]);
    let forged_path = cfg.paths.receipt_path("WO-E2E-forged", false);
    atomic_write_str(
        &forged_path,
        &serde_json::to_string_pretty(&forged).unwrap(),
    )
    .unwrap();
    let chk_forged = check_receipt("WO-E2E-forged", None, &cfg);
    assert_eq!(chk_forged.verdict, CheckVerdict::Suspect);

    // 9e. Missing receipt -> `NO_RECEIPT`; Dry-run receipt -> `FAILED`
    assert_eq!(
        check_receipt("WO-DOES-NOT-EXIST", None, &cfg).verdict,
        CheckVerdict::NoReceipt
    );
    let dry_path = cfg.paths.receipt_path("WO-E2E-dwake", true);
    assert_eq!(
        check_receipt(dry_path.to_str().unwrap(), None, &cfg).verdict,
        CheckVerdict::Failed
    );

    // 9f. A pure `wake`/`sleep` receipt has no core steps but IS a valid execution record.
    let mut ws_only = r_ws.receipt.clone().expect("wake/sleep receipt");
    ws_only.wo_id = "WO-E2E-wsonly".into();
    ws_only
        .steps
        .retain(|s| matches!(s.verb.as_str(), "wake" | "sleep"));
    ws_only.post = None;
    ws_only.deltas = Some(ReceiptDeltas {
        coins: Some(0),
        tc: None,
        hunger: None,
    });
    ws_only.ledger_new = Some(Vec::new());
    let ws_only_path = cfg.paths.receipt_path("WO-E2E-wsonly", false);
    atomic_write_str(
        &ws_only_path,
        &serde_json::to_string_pretty(&ws_only).unwrap(),
    )
    .unwrap();
    let chk_ws_only = check_receipt("WO-E2E-wsonly", None, &cfg);
    assert_eq!(
        chk_ws_only.verdict,
        CheckVerdict::Verified,
        "{}",
        chk_ws_only.line
    );

    // 10. CLI helpers (`format_verbs_table`, `run_cli_lint`, `run_cli_run`, `run_cli_check`)
    let vtable = format_verbs_table(wt_protocol::global_registry());
    assert!(vtable.contains("expedition_start"));
    assert!(vtable.contains("warehouse_init"));
    assert_eq!(run_cli_verbs(), 0);

    let cli_wo_file = tmp.join("WO-CLI-001.json");
    fs::write(
        &cli_wo_file,
        serde_json::to_string_pretty(&make_order(
            "WO-CLI-001",
            "mshop",
            json!([{"npc_talk": {"npc": "陆账房", "message": "问好"}}]),
            json!([r#"me.block == "3,3""#]),
            json!(["delta(me.tc) == 600"]),
            "CLI 测试 tape:cli",
            None,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(run_cli_lint(&cli_wo_file, &cfg), 0);
    // Dry-run via CLI succeeds without `WTX_ACTOR`
    assert_eq!(run_cli_run(&cli_wo_file, true, &cfg).await, 0);
    // Live CLI without matching `WTX_ACTOR` returns exit code 2 (`NOT_EXECUTOR`)
    std::env::remove_var("WTX_ACTOR");
    assert_eq!(run_cli_run(&cli_wo_file, false, &cfg).await, 2);
    // Live CLI with matching `WTX_ACTOR` returns exit code 0 (`OK`), and `run_cli_check` returns 0 (`VERIFIED`)
    std::env::set_var("WTX_ACTOR", "mshop");
    assert_eq!(run_cli_run(&cli_wo_file, false, &cfg).await, 0);
    std::env::remove_var("WTX_ACTOR");
    assert_eq!(run_cli_check("WO-CLI-001", None, &cfg), 0);

    // 11. Additional E2E scenarios:
    //     - Anti-extinction & `gridplot` post assertion on `plant`;
    //     - Teammate `transfer_grid` (empty land OK, non-empty warehouse FAIL_GUARD);
    //     - `fill` reserved listing & `SELL_*` missing/exceeding `max_price`;
    //     - `check_receipt` with `fleet_status.json` cross-verification.
    let r_plant_ext = exec
        .execute_json(
            &make_order(
                "WO-E2E-plant-ext",
                "mfarm",
                json!([{"plant": {"species": "spd_aa00000003", "grid": "A:6,4:1,1"}}]),
                json!([r#"me.block == "5,4""#]),
                json!([r#"seeds["spd_aa00000003"].quantity == 0"#]),
                "防灭绝测试 A:6,4:1,1",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    // Note: `A:6,4:1,1` is in `6,4` while `pre` said `5,4` -> caught statically by `lint` (`REJECT`)!
    assert_eq!(r_plant_ext.verdict, Verdict::Reject);

    // Move `mfarm` back to `6,4` in mock state and test runtime `plant` guard + successful `plant`
    world
        .lock()
        .accts
        .get_mut("tok-mfarm-secret-token")
        .unwrap()
        .block = "6,4".into();
    let r_plant_guard = exec
        .execute_json(
            &make_order(
                "WO-E2E-plant-g",
                "mfarm",
                json!([{"plant": {"species": "spd_aa00000003", "grid": "A:6,4:1,1"}}]),
                json!([r#"me.block == "6,4""#]),
                json!([r#"seeds["spd_aa00000003"].quantity == 0"#]),
                "防灭绝拦截 A:6,4:1,1",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_plant_guard.verdict, Verdict::FailGuard);
    assert!(r_plant_guard.detail.contains("防灭绝"));

    let r_plant_ok = exec
        .execute_json(
            &make_order(
                "WO-E2E-plant-ok",
                "mfarm",
                json!([{"plant": {"species": "spd_aa00000001", "grid": "A:6,4:1,1"}}]),
                json!([r#"me.block == "6,4""#]),
                json!([
                    r#"delta(seeds["spd_aa00000001"].quantity) == -1"#,
                    r#"gridplot["A:6,4:1,1"].status == "GROWING""#
                ]),
                "种向日葵 A:6,4:1,1",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_plant_ok.verdict, Verdict::Ok, "{}", r_plant_ok.line);

    // Teammate `transfer_grid`: non-empty warehouse `A:6,4:0,0` rejected, empty `A:6,4:2,0` succeeds without payment!
    let r_team_wh = exec
        .execute_json(
            &make_order(
                "WO-E2E-teamwh",
                "my5",
                json!([{"transfer_grid": {"grid": "A:6,4:0,0", "to": "mfarm"}}]),
                json!([r#"me.block == "6,4""#]),
                json!([r#"owned["A:6,4:0,0"] == false"#]),
                "过户满仓给队友 A:6,4:0,0",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_team_wh.verdict, Verdict::FailGuard);
    assert!(r_team_wh.detail.contains("清空"));

    let r_team_empty = exec
        .execute_json(
            &make_order(
                "WO-E2E-teamok",
                "my5",
                json!([{"transfer_grid": {"grid": "A:6,4:2,0", "to": "mfarm"}}]),
                json!([r#"me.block == "6,4""#]),
                json!([r#"owned["A:6,4:2,0"] == false"#]),
                "过户空地给队友 A:6,4:2,0",
                None,
            ),
            false,
            Some(true),
        )
        .await;
    assert_eq!(r_team_empty.verdict, Verdict::Ok, "{}", r_team_empty.line);

    // `fleet_status.json` cross-verification in `check_receipt`
    let fleet_ok_file = tmp.join("fleet_ok.json");
    fs::write(
        &fleet_ok_file,
        serde_json::to_string(&json!({"rows": [{"slug": "mshop", "blk": "3,3"}]})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        check_receipt("WO-CLI-001", Some(&fleet_ok_file), &cfg).verdict,
        CheckVerdict::Verified
    );

    let fleet_mismatch_file = tmp.join("fleet_bad.json");
    fs::write(
        &fleet_mismatch_file,
        serde_json::to_string(&json!({"rows": [{"slug": "mshop", "blk": "0,0"}]})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        check_receipt("WO-CLI-001", Some(&fleet_mismatch_file), &cfg).verdict,
        CheckVerdict::Suspect
    );

    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// check.rs: wall-clock timeout of `wo run` (`run_timeout()` + `FAIL_TIMEOUT` / exit 3)
// ============================================================================

#[tokio::test]
async fn test_run_cli_run_reports_fail_timeout_when_execution_exceeds_wall_clock() {
    let tmp = temp_test_dir("timeout");
    let cred_dir = tmp.join("credentials");
    write_test_creds(&cred_dir);

    // Mock server that accepts connections but never answers: every `GET /me` hangs until the
    // client's own per-request timeout fires, so `run_locked` takes far longer than 1s.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock);
        }
    });

    let wo_file = tmp.join("WO-TIMEOUT-001.json");
    fs::write(
        &wo_file,
        serde_json::to_string_pretty(&make_order(
            "WO-TIMEOUT-001",
            "mfarm",
            json!([{"gather": {}}]),
            json!([r#"me.block == "6,4""#]),
            json!(["delta(inv.ore) >= 0"]),
            "超时测试 tape:timeout",
            None,
        ))
        .unwrap(),
    )
    .unwrap();

    let cfg = WoConfig::from_env()
        .with_repo_root(&tmp)
        .with_cred_dir(&cred_dir)
        .with_state_dir(&tmp.join("state"))
        .with_base_url(&base_url);
    // The bound must really be the 1s wall clock, not `client_config.timeout * 10`.
    std::env::set_var("WO_RUN_TIMEOUT_SECS", "1");
    assert_eq!(
        cfg.run_timeout(),
        Some(std::time::Duration::from_secs(1)),
        "WO_RUN_TIMEOUT_SECS must override the client-derived default"
    );

    std::env::set_var("WTX_ACTOR", "mfarm");
    let started = std::time::Instant::now();
    let code = run_cli_run(&wo_file, false, &cfg).await;
    let elapsed = started.elapsed();
    std::env::remove_var("WTX_ACTOR");
    std::env::remove_var("WO_RUN_TIMEOUT_SECS");

    // Exit code 3 == wall-clock timeout; the call must return as soon as the bound fires
    // instead of waiting for the 30s per-request HTTP timeout.
    assert_eq!(code, 3, "timed-out `wo run` must exit with 3");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "run_cli_run returned after {elapsed:?}, i.e. it did not honour the 1s bound"
    );
    // A timeout must not leave a receipt behind (the run never finished)...
    assert!(!cfg.paths.receipt_path("WO-TIMEOUT-001", false).exists());
    // ...and must not be recorded as a counted attempt (no `FAIL_TIMEOUT` in `.attempts.jsonl`),
    // so a later retry is neither blocked by the changed-sha check nor escalated.
    let attempts = cfg.paths.attempts_path("WO-TIMEOUT-001");
    if attempts.exists() {
        let log = fs::read_to_string(&attempts).unwrap();
        assert!(
            !log.contains("FAIL_TIMEOUT"),
            "aborted run must not be logged as an attempt: {log}"
        );
    }

    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// lint.rs: `LintReport::core_steps` ⇄ `LintStep::is_core` / `bookend()` contract
// ============================================================================

#[test]
fn core_steps_matches_is_core_and_bookend() {
    let store = sample_cred_store();
    let opts = LintOptions::default();
    let wo = make_order(
        "WO-CORE-1",
        "mfarm",
        json!([{"wake": {}}, {"gather": {}}, {"sleep": {}}]),
        json!([r#"me.block == "3,3""#]),
        json!(["delta(inv.ore) >= 0"]),
        "广场采集 tape:1",
        None,
    );
    let rep = lint_json(&wo, None, &store, &opts);
    assert!(rep.errors.is_empty(), "unexpected lint errors: {:?}", rep.errors);

    // `core_steps` must be exactly the steps where `is_core()` holds, in order.
    let core: Vec<&LintStep> = rep.core_steps();
    assert_eq!(core.len(), 1);
    assert_eq!(core[0].verb, "gather");
    let expected: Vec<usize> = rep
        .steps
        .iter()
        .filter(|s| s.is_core())
        .map(|s| s.n)
        .collect();
    assert_eq!(core.iter().map(|s| s.n).collect::<Vec<_>>(), expected);

    // `is_core()` ⇔ `bookend()` is `None` (single source of truth for the judgment).
    for s in &rep.steps {
        assert_eq!(s.is_core(), s.bookend().is_none(), "verb {}", s.verb);
    }
    // Registry-built specs keep `bookend()` identical to the `spec.bookend` field.
    for s in &rep.steps {
        assert_eq!(s.bookend(), s.spec.bookend, "verb {}", s.verb);
    }
    assert_eq!(rep.steps[0].bookend(), Some(Bookend::First));
    assert_eq!(rep.steps[2].bookend(), Some(Bookend::Last));
}
