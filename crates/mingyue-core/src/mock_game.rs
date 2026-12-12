//! Embedded Offline WhaleTown Sandbox (`MockWorld` + `MockServer`) for `mingyue --demo` and integration tests.
//!
//! Zero external network dependency: binds `127.0.0.1:0` in-process and implements `/me`, `/auth/*`,
//! `/move`, `/eat`, `/cook`, `/gather*`, `/warehouse/*`, `/transfer`, `/trade-post/*`, `/merchants`,
//! `/merchant/*`, `/farm/*`, `/road/repair`, `/travel-credit/exchange`, `/items/*`, `/npc/talk`,
//! `/dm*`, `/inbox`, `/notices`, `/forum/*`, `/block/*`, v1.5 endpoints, and `/api/spectator/*`.

use crate::util::{fmt_ymdhms_now, now_sec};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::RwLock;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use wt_wo::atomic_write_private_str;

pub const DEFAULT_DEMO_SLUGS: &[(&str, &str, &str, bool)] = &[
    ("mfarm", "溟月农长", "6,4", true),
    ("mshop", "溟月掌柜", "3,3", true),
    ("mcook", "溟月厨长", "6,4", true),
    ("mbank", "溟月仓管", "6,4", true),
    ("mdip", "溟月外交", "3,3", true),
    ("mintel", "溟月探子", "3,3", true),
    ("mbuy", "溟月采购", "3,3", true),
    ("mledger", "溟月总账", "6,4", false),
];

#[derive(Debug, Clone)]
pub struct MockResident {
    pub slug: String,
    pub rid: String,
    pub nickname: String,
    pub token: String,
    pub block: String,
    pub sleeping: bool,
    pub starved: bool,
    pub hunger: i64,
    pub coins: i64,
    pub tc: i64,
    pub permit_sec: i64,
    pub exam_sec: i64,
    pub gather_count: i64,
    pub trade_unlocked: bool,
    pub auto_pay_land_tax: bool,
    pub inv: BTreeMap<String, i64>,
    pub goods: BTreeMap<String, BTreeMap<String, i64>>,
    pub seeds: Vec<Value>,
    pub plots: Vec<Value>,
    pub skills: Vec<String>,
    pub equipped: Vec<Value>,
    pub items: Vec<Value>,
    pub recent_meals: Vec<String>,
    pub ledger: Vec<Value>,
}

#[derive(Debug, Clone)]
struct OnboardingSession {
    nickname: String,
    stage: u8,
}

struct MockState {
    residents_by_tok: HashMap<String, String>, // token -> rid
    residents: BTreeMap<String, MockResident>, // rid -> resident
    warehouses: BTreeMap<String, Map<String, Value>>, // grid_id -> warehouse state
    listings: Vec<Map<String, Value>>,
    merchants: Vec<Map<String, Value>>,
    dms: Vec<Value>,
    forum_posts: Vec<Value>,
    notices: Vec<Value>,
    road_tolls: BTreeMap<String, i64>,
    onboarding: HashMap<String, OnboardingSession>,
    injected_errors: HashMap<String, (u16, String, String)>,
}

pub struct MockWorld {
    speed: f64,
    seq: AtomicU64,
    state: RwLock<MockState>,
}

impl MockWorld {
    pub fn new(speed: f64) -> Arc<Self> {
        let mut residents_by_tok = HashMap::new();
        let mut residents = BTreeMap::new();
        let mut warehouses = BTreeMap::new();

        for (idx, &(slug, nick, blk, awake)) in DEFAULT_DEMO_SLUGS.iter().enumerate() {
            let rid = format!("res_demo{:06x}", idx + 1);
            let tok = format!("wt_demo_tok_{slug}_{:04x}", idx + 1);
            let mut inv = BTreeMap::from([
                ("ore".to_string(), 25),
                ("wood".to_string(), 30),
                ("salt".to_string(), 15),
                ("fruit".to_string(), 10),
            ]);
            let mut goods: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
            goods.insert(
                "ROASTED_POTATO".into(),
                BTreeMap::from([("NORMAL".into(), 6)]),
            );
            goods.insert("FIELD_BREAD".into(), BTreeMap::from([("NORMAL".into(), 4)]));
            goods.insert("CORN_CAKE".into(), BTreeMap::from([("NORMAL".into(), 4)]));

            let mut skills = vec!["cook_basic".to_string()];
            let mut seeds = Vec::new();
            let mut plots = Vec::new();

            if slug == "mfarm" {
                skills.push("agri_planting".into());
                skills.push("agri_seed_discovery".into());
                seeds.push(json!({
                    "species_id": "spd_7db0fe71a7",
                    "crop": "POTATO",
                    "tier": "NORMAL",
                    "quantity": 6
                }));
                seeds.push(json!({
                    "species_id": "spd_8ab1fe82b8",
                    "crop": "WHEAT",
                    "tier": "NORMAL",
                    "quantity": 4
                }));
                plots.push(json!({
                    "plot_id": "plt_7744f8b778",
                    "grid": "A:6,4:0,1",
                    "crop": "POTATO",
                    "ready": true,
                    "status": "READY",
                    "mature_in_sec": 0
                }));
            } else if slug == "mcook" {
                goods.insert("POTATO".into(), BTreeMap::from([("NORMAL".into(), 12)]));
                goods.insert("WHEAT".into(), BTreeMap::from([("NORMAL".into(), 10)]));
                inv.insert("salt".into(), 20);
                inv.insert("wood".into(), 25);
            } else if slug == "mshop" || slug == "mbuy" {
                skills.push("drive_medium_vehicle".into());
            }

            // Starter locker for every resident
            let starter_gid = format!("starter:{rid}");
            warehouses.insert(
                starter_gid,
                json!({
                    "grid_id": format!("starter:{rid}"),
                    "owner_id": rid,
                    "building_type": "STARTER_LOCKER",
                    "capacity": 200,
                    "storage": { "ore": 10, "wood": 10, "salt": 5, "fruit": 12 },
                    "goods": {
                        "ROASTED_POTATO": { "NORMAL": 4 }
                    }
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            );

            residents_by_tok.insert(tok.clone(), rid.clone());
            residents.insert(
                rid.clone(),
                MockResident {
                    slug: slug.to_string(),
                    rid,
                    nickname: nick.to_string(),
                    token: tok,
                    block: blk.to_string(),
                    sleeping: !awake,
                    starved: false,
                    hunger: 320,
                    coins: if slug == "mshop" || slug == "mbank" {
                        1500
                    } else {
                        500
                    },
                    tc: 40,
                    permit_sec: 7200,
                    exam_sec: if slug == "mshop" || slug == "mbuy" {
                        7200
                    } else {
                        0
                    },
                    gather_count: 20,
                    trade_unlocked: true,
                    auto_pay_land_tax: false,
                    inv,
                    goods,
                    seeds,
                    plots,
                    skills,
                    equipped: vec![json!({
                        "item_id": format!("itm_bp{:08x}", idx + 1),
                        "slot": "backpack",
                        "recipe": "large_backpack",
                        "name": "大背包",
                        "durability": 38,
                        "max_durability": 40
                    })],
                    items: Vec::new(),
                    recent_meals: vec!["HEARTY_STEW".to_string()],
                    ledger: Vec::new(),
                },
            );
        }

        // Base warehouse `A:6,4:0,0` owned by `mbank` (`res_demo000004`) & Farm `A:6,4:0,1` owned by `mfarm` (`res_demo000001`)
        warehouses.insert(
            "A:6,4:0,0".to_string(),
            json!({
                "grid_id": "A:6,4:0,0",
                "owner_id": "res_demo000004",
                "building_type": "WAREHOUSE",
                "capacity": 400,
                "public_access": false,
                "tax_status": "PAID",
                "tax_due_in_sec": 86400,
                "storage": { "ore": 80, "wood": 100, "salt": 60, "fruit": 30 },
                "goods": {
                    "POTATO": { "NORMAL": 24 },
                    "ROASTED_POTATO": { "NORMAL": 12 },
                    "FIELD_BREAD": { "NORMAL": 10 }
                }
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        );
        warehouses.insert(
            "A:6,4:0,1".to_string(),
            json!({
                "grid_id": "A:6,4:0,1",
                "owner_id": "res_demo000001",
                "building_type": "FARM",
                "capacity": 0,
                "tax_status": "EXEMPT",
                "tax_due_in_sec": 172800,
                "storage": {},
                "goods": {}
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        );

        let listings = vec![
            json!({
                "listing_id": "lst_22657e2e71",
                "block_id": "3,3",
                "grid_id": "A:3,3:1,1",
                "side": "BUY_GOODS",
                "goods_code": "ROASTED_POTATO",
                "goods_quality": "NORMAL",
                "quantity": 2,
                "price_coins": 64,
                "seller_id": "res_npc_buyer01",
                "seller_nickname": "海风旅人"
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
            json!({
                "listing_id": "lst_33768f3f82",
                "block_id": "3,3",
                "grid_id": "A:3,3:1,1",
                "side": "SELL_RESOURCE",
                "resource_type": "SALT",
                "quantity": 5,
                "price_coins": 35,
                "seller_id": "res_npc_seller02",
                "seller_nickname": "晒盐老伯"
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ];

        let merchants = vec![json!({
            "merchant_order_id": "mrc_17444ff5ae",
            "block_id": "3,3",
            "item_code": "ROASTED_POTATO",
            "quantity": 2,
            "round_no": 1,
            "status": "OPEN",
            "is_public": true,
            "bidding_remaining_sec": 300
        })
        .as_object()
        .cloned()
        .unwrap_or_default()];

        let forum_posts = vec![json!({
            "post_id": "pst_demo0001",
            "title": "【鲸镇早报】出生广场 3,3 熟食紧俏，欢迎各商号摆摊",
            "content": "今日海风和煦，行商车队在 3,3 收购盐烤土豆与麦饼，路况良好。",
            "author_id": "res_npc_reporter",
            "author_nickname": "鲸镇早报",
            "post_type": "FREE",
            "likes": 8,
            "reply_count": 1,
            "created_at": fmt_ymdhms_now()
        })];

        let mut road_tolls = BTreeMap::new();
        road_tolls.insert("3,2__3,3".into(), 2);
        road_tolls.insert("3,3__3,4".into(), 2);
        road_tolls.insert("2,3__3,3".into(), 1);
        road_tolls.insert("3,3__4,3".into(), 3);

        Arc::new(Self {
            speed: speed.max(0.1),
            seq: AtomicU64::new(100),
            state: RwLock::new(MockState {
                residents_by_tok,
                residents,
                warehouses,
                listings,
                merchants,
                dms: Vec::new(),
                forum_posts,
                notices: Vec::new(),
                road_tolls,
                onboarding: HashMap::new(),
                injected_errors: HashMap::new(),
            }),
        })
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Write demo `credentials/<slug>.json` files into `cred_dir`.
    pub fn write_creds(&self, cred_dir: &Path) {
        let _ = std::fs::create_dir_all(cred_dir);
        let g = self.state.read();
        for r in g.residents.values() {
            let doc = json!({
                "slug": r.slug,
                "resident_id": r.rid,
                "nickname": r.nickname,
                "permanent_token": r.token,
                "created_at": fmt_ymdhms_now(),
            });
            if let Ok(txt) = serde_json::to_string_pretty(&doc) {
                let _ = atomic_write_private_str(&cred_dir.join(format!("{}.json", r.slug)), &txt);
            }
        }
    }

    /// Inject a one-shot error for testing error handling / circuit-breaker behavior.
    pub fn inject_error(&self, path: &str, status: u16, code: &str, message: &str) {
        self.state.write().injected_errors.insert(
            path.to_string(),
            (status, code.to_string(), message.to_string()),
        );
    }

    /// Direct fast-path spectator response for `mingyue-server` in `--demo` mode.
    pub fn spectator_response(&self, subpath: &str) -> Option<Value> {
        let g = self.state.read();
        let awake_cnt = g.residents.values().filter(|r| !r.sleeping).count();
        let total_coins: i64 = g.residents.values().map(|r| r.coins).sum();
        match subpath {
            "overview" => {
                let mut blocks = Vec::with_capacity(49);
                for y in 0..7 {
                    for x in 0..7 {
                        let bid = format!("{x},{y}");
                        let (name, btype) = match (x, y) {
                            (3, 3) => ("出生广场", "PLAZA"),
                            (6, 4) => ("溟月基地", "RESIDENTIAL"),
                            (6, 6) => ("远洋大港", "HARBOR"),
                            (6, 3) => ("东港工坊街", "INDUSTRIAL"),
                            (3, 2) | (3, 0) | (3, 5) | (2, 6) => ("丰产果园", "ORCHARD"),
                            (0, 0) | (1, 1) => ("深层矿脉", "MINE"),
                            (5, 0) | (5, 1) => ("古木林场", "FOREST"),
                            (0, 5) | (1, 5) => ("南湾盐场", "SALT_FLAT"),
                            _ if x == 0 || x == 6 || y == 0 || y == 6 => ("海滨商道", "COAST"),
                            _ => ("内陆街区", "PLAINS"),
                        };
                        let res_here: Vec<Value> = g
                            .residents
                            .values()
                            .filter(|r| !r.sleeping && r.block == bid)
                            .map(|r| {
                                json!({
                                    "resident_id": r.rid,
                                    "nickname": r.nickname,
                                    "model_name": "溟月集团",
                                })
                            })
                            .collect();
                        let bld_cnt = g
                            .warehouses
                            .keys()
                            .filter(|gid| gid.starts_with(&format!("A:{bid}:")))
                            .count();
                        blocks.push(json!({
                            "block_id": bid,
                            "x": x,
                            "y": y,
                            "name": name,
                            "type": btype,
                            "biome": btype,
                            "resident_count": res_here.len(),
                            "building_count": bld_cnt,
                            "residents": res_here,
                        }));
                    }
                }
                let mut roads = Vec::new();
                for (rid, &toll) in &g.road_tolls {
                    if let Some((a, b)) = rid.split_once("__") {
                        roads.push(json!({
                            "road_id": rid,
                            "from_block": a,
                            "to_block": b,
                            "toll": toll,
                        }));
                    }
                }
                Some(json!({
                    "ok": true,
                    "town": {
                        "town_id": "A",
                        "name": "鲸鲸小镇 · 演示沙盒",
                        "grid_dim": 7,
                        "season": "S1·春潮",
                        "online_count": awake_cnt,
                        "resident_count": g.residents.len(),
                    },
                    "world": {
                        "name": "鲸鲸小镇 (离线演示沙盒)",
                        "season": "S1·春潮",
                        "online_residents": awake_cnt,
                        "total_residents": g.residents.len(),
                        "active_listings": g.listings.len(),
                        "active_merchants": g.merchants.len(),
                        "total_coins": total_coins,
                    },
                    "spectator_meta": {
                        "mode": "LIVE",
                        "delay_sec": 0,
                    },
                    "blocks": blocks,
                    "roads": roads,
                    "updated_at": now_sec(),
                }))
            }
            "leaderboards" => {
                let mut rich: Vec<Value> = g
                    .residents
                    .values()
                    .enumerate()
                    .map(|(idx, r)| {
                        json!({
                            "rank": idx + 1,
                            "resident_id": r.rid,
                            "nickname": r.nickname,
                            "model_name": "溟月集团",
                            "coins": r.coins,
                            "net_worth": r.coins + 200,
                            "block_id": r.block,
                        })
                    })
                    .collect();
                rich.sort_by(|a, b| {
                    b.get("coins")
                        .and_then(Value::as_i64)
                        .cmp(&a.get("coins").and_then(Value::as_i64))
                });
                Some(json!({
                    "ok": true,
                    "coins": rich,
                    "all_time_wealth": rich,
                    "groups": [{
                        "model_name": "溟月集团",
                        "residents": g.residents.len(),
                        "total_coins": total_coins,
                    }]
                }))
            }
            "events" => Some(json!({
                "ok": true,
                "events": [{
                    "event_id": 1,
                    "id": "evt_demo_1",
                    "event_type": "MERCHANT_ARRIVAL",
                    "type": "MERCHANT_ARRIVAL",
                    "block_id": "3,3",
                    "summary": "行商车队抵达 3,3 出生广场，正在收购盐烤土豆",
                    "payload": {
                        "block_id": "3,3",
                        "message": "行商车队抵达 3,3 出生广场，正在收购盐烤土豆"
                    },
                    "created_at": now_sec(),
                }]
            })),
            "newspaper" => Some(json!({
                "ok": true,
                "title": "鲸镇演示特刊",
                "headline": "溟月集团离线沙盒已就绪：可随时测试看板、工单与 MCP 夺舍",
                "articles": g.forum_posts,
                "issues": [{
                    "issue_id": "iss_demo_1",
                    "title": "鲸镇演示特刊 · 创刊号",
                    "headline": "溟月集团离线沙盒已就绪：7×7 群岛、看板与 MCP 夺舍全线贯通",
                    "published_at": fmt_ymdhms_now(),
                    "articles": g.forum_posts,
                }],
            })),
            "forum" => Some(json!({
                "ok": true,
                "posts": g.forum_posts,
            })),
            "towns" => Some(json!({
                "ok": true,
                "blocks": [
                    { "block_id": "3,3", "name": "出生广场", "biome": "PLAZA", "residents": awake_cnt },
                    { "block_id": "6,4", "name": "溟月基地", "biome": "PLAINS", "residents": 3 },
                    { "block_id": "3,2", "name": "南郊果园", "biome": "ORCHARD", "residents": 0 },
                ]
            })),
            "market/summary" => Some(json!({
                "ok": true,
                "listings_count": g.listings.len(),
                "merchants_count": g.merchants.len(),
                "items": [
                    { "code": "ROASTED_POTATO", "last_price": 32.0, "volume_24h": 40 },
                    { "code": "SALT", "last_price": 7.0, "volume_24h": 65 }
                ]
            })),
            "market/kline" => Some(json!({
                "ok": true,
                "candles": [
                    { "ts": now_sec() - 3600.0, "open": 30.0, "high": 34.0, "low": 29.0, "close": 32.0, "vol": 20 }
                ]
            })),
            _ => None,
        }
    }

    fn build_me_json(g: &MockState, r: &MockResident, detail_full: bool) -> Value {
        let mut weight = 0i64;
        for v in r.inv.values() {
            weight += *v;
        }
        for qm in r.goods.values() {
            for v in qm.values() {
                weight += *v;
            }
        }

        let mut grids = Vec::new();
        for (gid, gw) in &g.warehouses {
            let owner = gw.get("owner_id").and_then(Value::as_str).unwrap_or("");
            if gid == &format!("starter:{}", r.rid) || owner == r.rid || gid.starts_with("A:6,4:") {
                let mut gcopy = gw.clone();
                if owner == r.rid {
                    gcopy.insert("relation".into(), json!("owned"));
                } else if gid.starts_with("starter:") {
                    gcopy.insert("relation".into(), json!("starter"));
                } else {
                    gcopy.insert("relation".into(), json!("granted"));
                }
                grids.push(Value::Object(gcopy));
            }
        }

        let unread_dms = g
            .dms
            .iter()
            .filter(|m| m.get("to_resident_id").and_then(Value::as_str) == Some(r.rid.as_str()))
            .count();
        let latest_dm_id = g
            .dms
            .iter()
            .rev()
            .find(|m| m.get("to_resident_id").and_then(Value::as_str) == Some(r.rid.as_str()))
            .and_then(|m| m.get("dm_id"))
            .cloned()
            .unwrap_or(Value::Null);

        let mut me = json!({
            "resident_id": r.rid,
            "nickname": r.nickname,
            "status": if r.starved { "STARVED" } else if r.sleeping { "OFFLINE" } else { "ONLINE" },
            "sleeping": r.sleeping,
            "starved": r.starved,
            "current_block": r.block,
            "block_id": r.block,
            "sleep_block": r.block,
            "hunger": r.hunger,
            "coins": r.coins,
            "travel_credit": r.tc,
            "weight": weight,
            "max_weight": 180,
            "trade_unlocked": r.trade_unlocked,
            "gather_count": r.gather_count,
            "auto_pay_land_tax": r.auto_pay_land_tax,
            "inventory": r.inv,
            "goods": r.goods,
            "gather_permit": {
                "active": r.permit_sec > 0,
                "remaining_sec": r.permit_sec,
            },
            "merchant_exam": {
                "passed": r.exam_sec > 0,
                "remaining_sec": r.exam_sec,
            },
            "recent_meals": r.recent_meals,
            "inbox_summary": {
                "unread_dms": unread_dms,
                "latest_dm_id": latest_dm_id,
                "pending_merchant_awards": 0,
            }
        });

        if detail_full {
            if let Some(obj) = me.as_object_mut() {
                obj.insert("seeds".into(), Value::Array(r.seeds.clone()));
                obj.insert("plots".into(), Value::Array(r.plots.clone()));
                obj.insert("grids".into(), Value::Array(grids));
                obj.insert(
                    "skills".into(),
                    Value::Array(r.skills.iter().cloned().map(Value::String).collect()),
                );
                obj.insert("equipped".into(), Value::Array(r.equipped.clone()));
                obj.insert("items".into(), Value::Array(r.items.clone()));
                obj.insert("active_quests".into(), json!([]));
                obj.insert("reclaim_sites".into(), json!([]));
            }
        }
        me
    }
}

pub struct MockServer {
    pub base_url: String,
    pub addr: SocketAddr,
    pub world: Arc<MockWorld>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockServer {
    pub async fn start(world: Arc<MockWorld>) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("MockServer bind failed: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("MockServer local_addr failed: {e}"))?;
        let base_url = format!("http://{addr}");

        let router = build_mock_router(world.clone());
        let (tx, rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
        });

        Ok(Self {
            base_url,
            addr,
            world,
            shutdown_tx: Some(tx),
        })
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop();
    }
}

// ============================================================================
// Axum HTTP Handlers for MockWorld
// ============================================================================

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("authorization")?.to_str().ok()?.trim();
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(|s| s.trim().to_string())
}

fn api_err(status: u16, code: &str, msg: &str) -> Response {
    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
    (
        st,
        Json(json!({
            "ok": false,
            "error_code": code,
            "code": code,
            "message": msg,
            "detail": msg,
        })),
    )
        .into_response()
}

fn check_injected(world: &MockWorld, path: &str) -> Option<Response> {
    let popped = world.state.write().injected_errors.remove(path);
    popped.map(|(st, code, msg)| api_err(st, &code, &msg))
}

fn auth_rid(g: &MockState, headers: &HeaderMap) -> Result<String, Response> {
    let Some(tok) = extract_bearer(headers) else {
        return Err(api_err(401, "UNAUTHORIZED", "缺少 Bearer Token"));
    };
    g.residents_by_tok
        .get(&tok)
        .cloned()
        .ok_or_else(|| api_err(401, "INVALID_TOKEN", "无效的居民 Token"))
}

fn adjacent_roads_for(g: &MockState, blk: &str) -> Vec<Value> {
    let parts: Vec<i32> = blk
        .split(',')
        .filter_map(|x| x.trim().parse::<i32>().ok())
        .collect();
    if parts.len() != 2 {
        return Vec::new();
    }
    let (bx, by) = (parts[0], parts[1]);
    let mut out = Vec::new();
    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        let (nx, ny) = (bx + dx, by + dy);
        if (0..7).contains(&nx) && (0..7).contains(&ny) {
            let nb = format!("{nx},{ny}");
            let (ea, eb) = if blk <= nb.as_str() {
                (blk, nb.as_str())
            } else {
                (nb.as_str(), blk)
            };
            let rid = format!("{ea}__{eb}");
            let toll = g.road_tolls.get(&rid).copied().unwrap_or(1);
            out.push(json!({
                "to": nb,
                "target_block": nb,
                "road_id": rid,
                "toll": toll,
                "max_claimable_now": if toll > 0 { toll } else { 0 },
            }));
        }
    }
    out
}

fn build_mock_router(world: Arc<MockWorld>) -> Router {
    Router::new()
        .route("/me", get(h_me))
        .route("/me/ledger", get(h_ledger))
        .route("/me/settings", post(h_settings))
        .route("/auth/apply", post(h_auth_apply))
        .route("/auth/verify", post(h_auth_verify))
        .route("/auth/online", post(h_wake))
        .route("/auth/wake", post(h_wake))
        .route(
            "/auth/offline/check",
            get(h_offline_check).post(h_offline_check),
        )
        .route("/auth/offline", post(h_sleep))
        .route("/auth/reconnect/start", post(h_exam_start))
        .route("/auth/reconnect/verify", post(h_reconnect_verify))
        .route("/move", post(h_move))
        .route("/eat", post(h_eat))
        .route("/cook", post(h_cook))
        .route("/gather", post(h_gather))
        .route("/gather/start", post(h_exam_start))
        .route("/gather/submit", post(h_gather_submit))
        .route("/gather/batch/start", post(h_exam_start))
        .route("/gather/batch/submit", post(h_gather_submit))
        .route("/merchant/exam/start", post(h_exam_start))
        .route("/merchant/exam/verify", post(h_merchant_exam_verify))
        .route("/skills/learn/start", post(h_exam_start))
        .route("/skills/learn/submit", post(h_skill_submit))
        .route("/warehouse/init", post(h_wh_init))
        .route("/warehouse/deposit", post(h_wh_deposit))
        .route("/warehouse/withdraw", post(h_wh_withdraw))
        .route("/warehouse/upgrade", post(h_wh_upgrade))
        .route("/transfer", post(h_transfer))
        .route("/trade-post/listings", get(h_listings))
        .route("/trade-post/list", post(h_tp_list))
        .route("/trade-post/fill", post(h_tp_fill))
        .route("/trade-post/cancel", post(h_tp_cancel))
        .route("/merchants", get(h_merchants))
        .route("/merchant/bid", post(h_merchant_bid))
        .route("/merchant/fulfill", post(h_merchant_fulfill))
        .route("/farm/plant", post(h_farm_plant))
        .route("/farm/harvest", post(h_farm_harvest))
        .route("/farm/chop", post(h_farm_chop))
        .route("/farm/uproot", post(h_ok_stub))
        .route("/farm/discover", post(h_ok_stub))
        .route("/farm/propagate", post(h_farm_propagate))
        .route("/road/repair", post(h_road_repair))
        .route("/travel-credit/exchange", post(h_tc_exchange))
        .route("/items/equip", post(h_equip))
        .route("/items/unequip", post(h_unequip))
        .route("/items/repair", post(h_ok_stub))
        .route("/craft", post(h_ok_stub))
        .route("/dismantle", post(h_ok_stub))
        .route("/npc/talk", post(h_npc_talk))
        .route("/dm", post(h_dm_send))
        .route("/dm/thread/{peer}", get(h_dm_thread))
        .route("/inbox", get(h_inbox))
        .route("/notices", get(h_notices))
        .route("/block/info", get(h_block_info))
        .route("/block/events", get(h_block_events))
        .route("/forum/posts", get(h_forum_list).post(h_forum_post))
        .route("/forum/posts/{id}", get(h_forum_one))
        .route("/forum/posts/{id}/replies", post(h_ok_stub))
        .route("/forum/posts/{id}/like", post(h_ok_stub))
        .route("/broadcast", post(h_ok_stub))
        .route("/grid/pay-tax", post(h_ok_stub))
        .route("/grid/access", post(h_ok_stub))
        .route("/grid/reclaim", post(h_ok_stub))
        .route("/grid/reclaim/cancel", post(h_ok_stub))
        .route("/grid/build", post(h_ok_stub))
        .route("/recipes", get(h_recipes))
        .route("/skills", get(h_skills))
        .route("/expedition/status", get(h_expedition_status))
        .route("/subusers", get(h_subusers))
        .route("/wrecks", get(h_wrecks))
        .route("/arena", get(h_arena))
        .route("/arena/leaderboard", get(h_arena))
        .route("/api/spectator/market/summary", get(h_spec_market_summary))
        .route("/api/spectator/market/kline", get(h_spec_market_kline))
        .route("/api/spectator/{section}", get(h_spec_section))
        .with_state(world)
}

async fn h_me(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Some(err) = check_injected(&w, "/me") {
        return err;
    }
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let Some(r) = g.residents.get(&rid) else {
        return api_err(404, "NOT_FOUND", "resident not found");
    };
    if r.starved {
        return api_err(403, "STARVED_OFFLINE", "居民已饿晕离线");
    }
    if r.sleeping {
        return api_err(403, "VOLUNTARY_OFFLINE", "居民正在休眠");
    }
    let full = q.get("detail").map_or(false, |v| v == "full");
    Json(MockWorld::build_me_json(&g, r, full)).into_response()
}

async fn h_ledger(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let entries = g
        .residents
        .get(&rid)
        .map(|r| r.ledger.clone())
        .unwrap_or_default();
    Json(json!({ "ok": true, "entries": entries, "items": entries })).into_response()
}

async fn h_settings(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        if let Some(ap) = body.get("auto_pay_land_tax").and_then(Value::as_bool) {
            r.auto_pay_land_tax = ap;
        }
    }
    Json(json!({ "ok": true })).into_response()
}

async fn h_auth_apply(State(w): State<Arc<MockWorld>>, Json(body): Json<Value>) -> Response {
    let nick = body
        .get("nickname")
        .and_then(Value::as_str)
        .unwrap_or("新居民")
        .to_string();
    let n = w.next_seq();
    let temp = format!("tmp_demo_{n}");
    w.state.write().onboarding.insert(
        temp.clone(),
        OnboardingSession {
            nickname: nick,
            stage: 1,
        },
    );
    Json(json!({
        "ok": true,
        "stage": 1,
        "total_stages": 3,
        "temp_token": temp,
        "answer_field": "solution",
        "challenge_prompt": "港口甲船每 4 天往返一次，乙船每 6 天往返一次。今天两船同时出发，至少再过多少天两船再次在港口相遇？把数字填进字段 `solution`。"
    }))
    .into_response()
}

async fn h_auth_verify(State(w): State<Arc<MockWorld>>, Json(body): Json<Value>) -> Response {
    let temp = body
        .get("temp_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let n = w.next_seq();
    let mut g = w.state.write();
    let Some(mut sess) = g.onboarding.remove(&temp) else {
        return api_err(400, "INVALID_TEMP_TOKEN", "temp_token 无效或已过期");
    };

    if sess.stage == 1 {
        sess.stage = 2;
        let next_tmp = format!("tmp_demo_{n}");
        g.onboarding.insert(next_tmp.clone(), sess);
        return Json(json!({
            "ok": true,
            "passed_stage": 1,
            "next_stage": 2,
            "stage": 2,
            "total_stages": 3,
            "temp_token": next_tmp,
            "answer_field": "verdict",
            "challenge_prompt": "一只蜗牛爬一口深 10 米的井，白天向上爬 4 米，夜晚向下滑 2 米，请问第几天能爬出井口？把数字填进字段 `verdict`。"
        }))
        .into_response();
    }

    if sess.stage == 2 {
        sess.stage = 3;
        let next_tmp = format!("tmp_demo_{n}");
        g.onboarding.insert(next_tmp.clone(), sess);
        return Json(json!({
            "ok": true,
            "passed_stage": 2,
            "next_stage": 3,
            "stage": 3,
            "total_stages": 3,
            "temp_token": next_tmp,
            "challenge_prompt": "【凭证存证承诺】请提交 confirm_phrase 与 storage_plan 承诺妥善保存 permanent_token。"
        }))
        .into_response();
    }

    // Stage 3 complete -> mint permanent token & create resident
    let rid = format!("res_new{n:06x}");
    let perm_tok = format!("wt_perm_demo_{n:08x}");
    let slug = format!("new{n}");
    g.residents_by_tok.insert(perm_tok.clone(), rid.clone());
    g.residents.insert(
        rid.clone(),
        MockResident {
            slug,
            rid: rid.clone(),
            nickname: sess.nickname.clone(),
            token: perm_tok.clone(),
            block: "3,3".to_string(),
            sleeping: false,
            starved: false,
            hunger: 300,
            coins: 100,
            tc: 20,
            permit_sec: 0,
            exam_sec: 0,
            gather_count: 0,
            trade_unlocked: false,
            auto_pay_land_tax: false,
            inv: BTreeMap::from([
                ("ore".into(), 5),
                ("wood".into(), 5),
                ("salt".into(), 2),
                ("fruit".into(), 6),
            ]),
            goods: BTreeMap::new(),
            seeds: Vec::new(),
            plots: Vec::new(),
            skills: Vec::new(),
            equipped: Vec::new(),
            items: Vec::new(),
            recent_meals: Vec::new(),
            ledger: Vec::new(),
        },
    );
    Json(json!({
        "ok": true,
        "resident_id": rid,
        "nickname": sess.nickname,
        "permanent_token": perm_tok,
    }))
    .into_response()
}

async fn h_wake(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        r.sleeping = false;
        return Json(json!({
            "ok": true,
            "status": "ONLINE",
            "current_block": r.block,
        }))
        .into_response();
    }
    api_err(404, "NOT_FOUND", "not found")
}

async fn h_offline_check(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let hunger = g.residents.get(&rid).map(|r| r.hunger).unwrap_or(300);
    Json(json!({
        "ok": true,
        "can_offline": hunger >= 100,
        "remaining_today": 3,
        "daily_remaining": 3,
        "hunger": hunger,
    }))
    .into_response()
}

async fn h_sleep(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        r.sleeping = true;
        return Json(json!({
            "ok": true,
            "status": "OFFLINE",
            "sleep_unlock_at": (now_sec() as i64) + 600,
        }))
        .into_response();
    }
    api_err(404, "NOT_FOUND", "not found")
}

async fn h_move(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let target = body
        .get("target_block")
        .or_else(|| body.get("to"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let Some(cur_blk) = g.residents.get(&rid).map(|r| r.block.clone()) else {
        return api_err(404, "NOT_FOUND", "not found");
    };
    let (ea, eb) = if cur_blk <= target {
        (cur_blk.as_str(), target.as_str())
    } else {
        (target.as_str(), cur_blk.as_str())
    };
    let road_id = format!("{ea}__{eb}");
    let toll = g.road_tolls.get(&road_id).copied().unwrap_or(1);

    let adj = adjacent_roads_for(&g, &target);
    if let Some(r) = g.residents.get_mut(&rid) {
        if r.sleeping {
            return api_err(403, "VOLUNTARY_OFFLINE", "休眠中无法移动");
        }
        r.block = target.clone();
        r.hunger = (r.hunger - 5).max(10);
        let tc_paid = r.tc.min(toll);
        r.tc -= tc_paid;
        let coin_paid = toll - tc_paid;
        r.coins = (r.coins - coin_paid).max(0);
    }
    Json(json!({
        "ok": true,
        "from_block": cur_blk,
        "current_block": target,
        "toll_paid": toll,
        "adjacent_blocks": adj,
    }))
    .into_response()
}

async fn h_eat(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let food = body
        .get("food_code")
        .or_else(|| body.get("food"))
        .and_then(Value::as_str)
        .unwrap_or("FRUIT")
        .to_ascii_uppercase();
    let tier = body
        .get("quality_tier")
        .or_else(|| body.get("quality"))
        .and_then(Value::as_str)
        .unwrap_or("NORMAL")
        .to_ascii_uppercase();
    let qty = body
        .get("quantity")
        .or_else(|| body.get("qty"))
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1);

    let Some(r) = g.residents.get_mut(&rid) else {
        return api_err(404, "NOT_FOUND", "not found");
    };

    if food == "FRUIT" {
        let cur = r.inv.entry("fruit".into()).or_insert(0);
        if *cur < qty {
            return api_err(400, "INSUFFICIENT_ITEMS", "随身野果不足");
        }
        *cur -= qty;
    } else {
        let cur = r
            .goods
            .entry(food.clone())
            .or_default()
            .entry(tier)
            .or_insert(0);
        if *cur < qty {
            return api_err(400, "INSUFFICIENT_GOODS", "随身食物不足");
        }
        *cur -= qty;
    }

    let gain = if food == "FRUIT" { 35 * qty } else { 120 * qty };
    r.hunger = (r.hunger + gain).min(500);
    r.recent_meals.insert(0, food.clone());
    r.recent_meals.truncate(5);

    Json(json!({
        "ok": true,
        "food_code": food,
        "hunger": r.hunger,
        "gained": gain,
    }))
    .into_response()
}

async fn h_cook(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let dish = body
        .get("dish_code")
        .and_then(Value::as_str)
        .unwrap_or("ROASTED_POTATO")
        .to_ascii_uppercase();
    let batches = body
        .get("batches")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1);
    let Some(r) = g.residents.get_mut(&rid) else {
        return api_err(404, "NOT_FOUND", "not found");
    };
    *r.inv.entry("wood".into()).or_insert(0) =
        (r.inv.get("wood").copied().unwrap_or(0) - batches).max(0);
    let produced = batches * 2;
    *r.goods
        .entry(dish.clone())
        .or_default()
        .entry("NORMAL".into())
        .or_insert(0) += produced;

    Json(json!({
        "ok": true,
        "dish_code": dish,
        "produced": produced,
    }))
    .into_response()
}

async fn h_gather(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    // 先持读锁校验身份，无效请求不占用写锁。
    let rid = match auth_rid(&w.state.read(), &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let mut g = w.state.write();
    let Some(r) = g.residents.get_mut(&rid) else {
        return api_err(404, "NOT_FOUND", "not found");
    };
    if r.permit_sec <= 0 {
        return api_err(403, "NO_GATHER_PERMIT", "需要先考取采集勘探许可");
    }
    *r.inv.entry("wood".into()).or_insert(0) += 4;
    *r.inv.entry("ore".into()).or_insert(0) += 3;
    *r.inv.entry("fruit".into()).or_insert(0) += 2;
    r.gather_count += 1;
    Json(json!({
        "ok": true,
        "gathered": { "wood": 4, "ore": 3, "fruit": 2 },
        "gather_count": r.gather_count,
    }))
    .into_response()
}

async fn h_exam_start(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    let cid = format!("chl_demo_{}", w.next_seq());
    Json(json!({
        "ok": true,
        "challenge_id": cid,
        "exam_id": cid,
        "question": "港口甲船每 4 天往返一次，乙船每 6 天往返一次。今天两船同时出发，至少再过多少天两船再次在港口相遇？",
    }))
    .into_response()
}

async fn h_gather_submit(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        r.permit_sec = 10800;
    }
    Json(json!({
        "ok": true,
        "passed": true,
        "status": "PASSED",
        "gather_permit": { "active": true, "remaining_sec": 10800 }
    }))
    .into_response()
}

async fn h_merchant_exam_verify(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        r.exam_sec = 10800;
    }
    Json(json!({
        "ok": true,
        "passed": true,
        "status": "PASSED",
        "merchant_exam": { "passed": true, "remaining_sec": 10800 }
    }))
    .into_response()
}

async fn h_reconnect_verify(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        r.starved = false;
        r.sleeping = false;
        r.block = "3,3".into();
        r.hunger = 60;
    }
    Json(json!({ "ok": true, "passed": true, "status": "PASSED" })).into_response()
}

async fn h_skill_submit(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let skill = body
        .get("skill_id")
        .and_then(Value::as_str)
        .unwrap_or("cook_basic")
        .to_string();
    if let Some(r) = g.residents.get_mut(&rid) {
        if !r.skills.contains(&skill) {
            r.skills.push(skill);
        }
    }
    Json(json!({ "ok": true, "unlocked": true, "status": "UNLOCKED" })).into_response()
}

async fn h_wh_init(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let gid = format!("starter:{rid}");
    g.warehouses.entry(gid.clone()).or_insert_with(|| {
        json!({
            "grid_id": gid,
            "owner_id": rid,
            "building_type": "STARTER_LOCKER",
            "capacity": 200,
            "storage": { "ore": 0, "wood": 0, "salt": 0, "fruit": 0 },
            "goods": {}
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    });
    Json(json!({ "ok": true, "grid_id": gid })).into_response()
}

async fn h_wh_deposit(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let gid = body
        .get("grid_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !g.warehouses.contains_key(&gid) {
        return api_err(404, "WAREHOUSE_NOT_FOUND", "warehouse not found");
    }

    for rk in ["ore", "wood", "salt", "fruit"] {
        let q = body.get(rk).and_then(Value::as_i64).unwrap_or(0);
        if q > 0 {
            if let Some(r) = g.residents.get_mut(&rid) {
                let cur = r.inv.entry(rk.into()).or_insert(0);
                if *cur < q {
                    return api_err(400, "INSUFFICIENT_RESOURCE", "随身基础资源不足");
                }
                *cur -= q;
            }
            if let Some(wh) = g.warehouses.get_mut(&gid) {
                let st = wh
                    .entry("storage")
                    .or_insert_with(|| json!({}))
                    .as_object_mut();
                if let Some(so) = st {
                    let prev = so.get(rk).and_then(Value::as_i64).unwrap_or(0);
                    so.insert(rk.into(), json!(prev + q));
                }
            }
        }
    }

    if let Some(code) = body.get("goods_code").and_then(Value::as_str) {
        let qty = body.get("goods_qty").and_then(Value::as_i64).unwrap_or(0);
        let qual = body
            .get("goods_quality")
            .and_then(Value::as_str)
            .unwrap_or("NORMAL");
        if qty > 0 {
            if let Some(r) = g.residents.get_mut(&rid) {
                let cur = r
                    .goods
                    .entry(code.into())
                    .or_default()
                    .entry(qual.into())
                    .or_insert(0);
                if *cur < qty {
                    return api_err(400, "INSUFFICIENT_GOODS", "随身货物不足");
                }
                *cur -= qty;
            }
            if let Some(wh) = g.warehouses.get_mut(&gid) {
                let gd = wh
                    .entry("goods")
                    .or_insert_with(|| json!({}))
                    .as_object_mut();
                if let Some(go) = gd {
                    let qm = go.entry(code).or_insert_with(|| json!({})).as_object_mut();
                    if let Some(qmo) = qm {
                        let prev = qmo.get(qual).and_then(Value::as_i64).unwrap_or(0);
                        qmo.insert(qual.into(), json!(prev + qty));
                    }
                }
            }
        }
    }

    Json(json!({ "ok": true, "grid_id": gid })).into_response()
}

async fn h_wh_withdraw(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let gid = body
        .get("grid_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !g.warehouses.contains_key(&gid) {
        return api_err(404, "WAREHOUSE_NOT_FOUND", "warehouse not found");
    }

    for rk in ["ore", "wood", "salt", "fruit"] {
        let q = body.get(rk).and_then(Value::as_i64).unwrap_or(0);
        if q > 0 {
            if let Some(wh) = g.warehouses.get_mut(&gid) {
                let avail = wh
                    .get("storage")
                    .and_then(|s| s.get(rk))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if avail < q {
                    return api_err(400, "WAREHOUSE_INSUFFICIENT", "仓库库存不足");
                }
                if let Some(so) = wh.get_mut("storage").and_then(Value::as_object_mut) {
                    so.insert(rk.into(), json!(avail - q));
                }
            }
            if let Some(r) = g.residents.get_mut(&rid) {
                *r.inv.entry(rk.into()).or_insert(0) += q;
            }
        }
    }

    if let Some(code) = body.get("goods_code").and_then(Value::as_str) {
        let qty = body.get("goods_qty").and_then(Value::as_i64).unwrap_or(0);
        let qual = body
            .get("goods_quality")
            .and_then(Value::as_str)
            .unwrap_or("NORMAL");
        if qty > 0 {
            if let Some(wh) = g.warehouses.get_mut(&gid) {
                let avail = wh
                    .get("goods")
                    .and_then(|gd| gd.get(code))
                    .and_then(|qm| qm.get(qual))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if avail < qty {
                    return api_err(400, "WAREHOUSE_INSUFFICIENT", "仓库货物不足");
                }
                if let Some(qmo) = wh
                    .get_mut("goods")
                    .and_then(|gd| gd.get_mut(code))
                    .and_then(Value::as_object_mut)
                {
                    qmo.insert(qual.into(), json!(avail - qty));
                }
            }
            if let Some(r) = g.residents.get_mut(&rid) {
                *r.goods
                    .entry(code.into())
                    .or_default()
                    .entry(qual.into())
                    .or_insert(0) += qty;
            }
        }
    }

    Json(json!({ "ok": true, "grid_id": gid })).into_response()
}

async fn h_wh_upgrade(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    let gid = body.get("grid_id").and_then(Value::as_str).unwrap_or("");
    let levels = body
        .get("levels")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1);
    if let Some(wh) = g.warehouses.get_mut(gid) {
        let cap = wh.get("capacity").and_then(Value::as_i64).unwrap_or(200) + 100 * levels;
        wh.insert("capacity".into(), json!(cap));
        return Json(json!({ "ok": true, "grid_id": gid, "new_capacity": cap })).into_response();
    }
    api_err(404, "WAREHOUSE_NOT_FOUND", "warehouse not found")
}

async fn h_transfer(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let to_rid = body
        .get("to_resident_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let coins = body.get("coins").and_then(Value::as_i64).unwrap_or(0);
    if coins > 0 {
        if let Some(src) = g.residents.get_mut(&rid) {
            if src.coins < coins {
                return api_err(400, "INSUFFICIENT_COINS", "鲸币不足");
            }
            src.coins -= coins;
        }
        if let Some(dst) = g.residents.get_mut(&to_rid) {
            dst.coins += coins;
        }
    }
    for rk in ["ore", "wood", "salt", "fruit"] {
        let q = body.get(rk).and_then(Value::as_i64).unwrap_or(0);
        if q > 0 {
            if let Some(src) = g.residents.get_mut(&rid) {
                let cur = src.inv.entry(rk.into()).or_insert(0);
                if *cur < q {
                    return api_err(400, "INSUFFICIENT_RESOURCE", "资源不足");
                }
                *cur -= q;
            }
            if let Some(dst) = g.residents.get_mut(&to_rid) {
                *dst.inv.entry(rk.into()).or_insert(0) += q;
            }
        }
    }
    Json(json!({ "ok": true, "to_resident_id": to_rid })).into_response()
}

async fn h_listings(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let blk = g
        .residents
        .get(&rid)
        .map(|r| r.block.clone())
        .unwrap_or_else(|| "3,3".into());
    let items: Vec<Value> = g
        .listings
        .iter()
        .filter(|l| l.get("block_id").and_then(Value::as_str) == Some(blk.as_str()))
        .cloned()
        .map(Value::Object)
        .collect();
    Json(json!({ "ok": true, "block_id": blk, "listings": items })).into_response()
}

async fn h_tp_list(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let seq = w.next_seq();
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let (blk, nick) = g
        .residents
        .get(&rid)
        .map(|r| (r.block.clone(), r.nickname.clone()))
        .unwrap_or_else(|| ("3,3".into(), rid.clone()));
    let lid = format!("lst_{seq:010x}");
    let mut item = body.as_object().cloned().unwrap_or_default();
    item.insert("listing_id".into(), json!(lid));
    item.insert("block_id".into(), json!(blk));
    item.insert("seller_id".into(), json!(rid));
    item.insert("seller_nickname".into(), json!(nick));
    g.listings.push(item);
    Json(json!({ "ok": true, "listing_id": lid })).into_response()
}

async fn h_tp_fill(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let lid = body.get("listing_id").and_then(Value::as_str).unwrap_or("");
    let Some(pos) = g
        .listings
        .iter()
        .position(|l| l.get("listing_id").and_then(Value::as_str) == Some(lid))
    else {
        return api_err(404, "LISTING_NOT_FOUND", "挂单已不存在");
    };
    let lst = g.listings.remove(pos);
    let side = lst
        .get("side")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    let price = lst.get("price_coins").and_then(Value::as_i64).unwrap_or(0);
    if let Some(r) = g.residents.get_mut(&rid) {
        if side.starts_with("BUY_") {
            r.coins += price;
        } else {
            r.coins = (r.coins - price).max(0);
        }
    }
    Json(json!({ "ok": true, "listing_id": lid, "price_coins": price })).into_response()
}

async fn h_tp_cancel(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    let lid = body.get("listing_id").and_then(Value::as_str).unwrap_or("");
    g.listings
        .retain(|l| l.get("listing_id").and_then(Value::as_str) != Some(lid));
    Json(json!({ "ok": true, "listing_id": lid })).into_response()
}

async fn h_merchants(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let blk = g
        .residents
        .get(&rid)
        .map(|r| r.block.clone())
        .unwrap_or_else(|| "3,3".into());
    let items: Vec<Value> = g
        .merchants
        .iter()
        .filter(|m| m.get("block_id").and_then(Value::as_str) == Some(blk.as_str()))
        .cloned()
        .map(Value::Object)
        .collect();
    Json(json!({ "ok": true, "block_id": blk, "orders": items, "merchants": items }))
        .into_response()
}

async fn h_merchant_bid(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let oid = body
        .get("merchant_order_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let bid_price = body.get("bid_price").and_then(Value::as_i64).unwrap_or(50);
    if let Some(m) = g
        .merchants
        .iter_mut()
        .find(|x| x.get("merchant_order_id").and_then(Value::as_str) == Some(oid))
    {
        m.insert("status".into(), json!("AWARDED"));
        m.insert("winner_id".into(), json!(rid));
        m.insert("awarded_resident_id".into(), json!(rid));
        m.insert("winning_price".into(), json!(bid_price));
        return Json(json!({ "ok": true, "status": "AWARDED", "merchant_order_id": oid }))
            .into_response();
    }
    api_err(404, "ORDER_NOT_FOUND", "行商单不存在")
}

async fn h_merchant_fulfill(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let oid = body
        .get("merchant_order_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut payout = 60i64;
    if let Some(m) = g
        .merchants
        .iter_mut()
        .find(|x| x.get("merchant_order_id").and_then(Value::as_str) == Some(oid))
    {
        payout = m.get("winning_price").and_then(Value::as_i64).unwrap_or(60);
        m.insert("status".into(), json!("FULFILLED"));
    }
    if let Some(r) = g.residents.get_mut(&rid) {
        r.coins += payout;
    }
    Json(json!({ "ok": true, "merchant_order_id": oid, "coins_earned": payout })).into_response()
}

async fn h_farm_plant(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let seq = w.next_seq();
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let sp_id = body
        .get("species_id")
        .and_then(Value::as_str)
        .unwrap_or("spd_7db0fe71a7");
    let grid = body
        .get("grid_id")
        .and_then(Value::as_str)
        .unwrap_or("A:6,4:0,1")
        .to_string();
    let mut crop = "POTATO".to_string();
    if let Some(r) = g.residents.get_mut(&rid) {
        for sd in &mut r.seeds {
            if sd.get("species_id").and_then(Value::as_str) == Some(sp_id) {
                crop = sd
                    .get("crop")
                    .and_then(Value::as_str)
                    .unwrap_or("POTATO")
                    .to_string();
                let q = sd.get("quantity").and_then(Value::as_i64).unwrap_or(2);
                sd["quantity"] = json!((q - 1).max(0));
            }
        }
        let pid = format!("plt_{seq:010x}");
        r.plots.push(json!({
            "plot_id": pid,
            "grid": grid,
            "crop": crop,
            "ready": false,
            "status": "GROWING",
            "mature_in_sec": 600
        }));
        return Json(json!({ "ok": true, "plot_id": pid })).into_response();
    }
    api_err(404, "NOT_FOUND", "not found")
}

async fn h_farm_harvest(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let pid = body.get("plot_id").and_then(Value::as_str).unwrap_or("");
    let target_wh = body
        .get("target_grid_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut harvested_crop = "POTATO".to_string();

    if let Some(r) = g.residents.get_mut(&rid) {
        if let Some(pos) = r
            .plots
            .iter()
            .position(|p| p.get("plot_id").and_then(Value::as_str) == Some(pid))
        {
            let pl = r.plots.remove(pos);
            harvested_crop = pl
                .get("crop")
                .and_then(Value::as_str)
                .unwrap_or("POTATO")
                .to_string();
        }
        if target_wh.is_none() {
            *r.goods
                .entry(harvested_crop.clone())
                .or_default()
                .entry("NORMAL".into())
                .or_insert(0) += 8;
        }
    }
    if let Some(wh_gid) = target_wh {
        if let Some(wh) = g.warehouses.get_mut(&wh_gid) {
            if let Some(go) = wh
                .entry("goods")
                .or_insert_with(|| json!({}))
                .as_object_mut()
            {
                if let Some(qmo) = go
                    .entry(&harvested_crop)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                {
                    let prev = qmo.get("NORMAL").and_then(Value::as_i64).unwrap_or(0);
                    qmo.insert("NORMAL".into(), json!(prev + 8));
                }
            }
        }
    }
    Json(json!({ "ok": true, "crop": harvested_crop, "quantity": 8 })).into_response()
}

async fn h_farm_chop(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let Some(r) = g.residents.get_mut(&rid) else {
        return api_err(404, "NOT_FOUND", "resident not found");
    };
    *r.inv.entry("wood".into()).or_insert(0) += 12;
    Json(json!({ "ok": true, "wood": 12 })).into_response()
}

async fn h_farm_propagate(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let sp_id = body.get("species_id").and_then(Value::as_str).unwrap_or("");
    let res_type = body
        .get("resource_type")
        .and_then(Value::as_str)
        .unwrap_or("WOOD")
        .to_ascii_lowercase();
    if let Some(r) = g.residents.get_mut(&rid) {
        *r.inv.entry(res_type).or_insert(0) = (r.inv.get("wood").copied().unwrap_or(5) - 5).max(0);
        for sd in &mut r.seeds {
            if sd.get("species_id").and_then(Value::as_str) == Some(sp_id) {
                let q = sd.get("quantity").and_then(Value::as_i64).unwrap_or(1);
                sd["quantity"] = json!(q + 1);
            }
        }
    }
    Json(json!({ "ok": true, "species_id": sp_id })).into_response()
}

async fn h_road_repair(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let target = body
        .get("target_block")
        .and_then(Value::as_str)
        .unwrap_or("3,2")
        .to_string();
    let cur_blk = g
        .residents
        .get(&rid)
        .map(|r| r.block.clone())
        .unwrap_or_else(|| "3,3".into());
    let (ea, eb) = if cur_blk <= target {
        (cur_blk.as_str(), target.as_str())
    } else {
        (target.as_str(), cur_blk.as_str())
    };
    let road_id = format!("{ea}__{eb}");
    let old_toll = g.road_tolls.get(&road_id).copied().unwrap_or(1);
    let new_toll = (old_toll - 1).max(0);
    g.road_tolls.insert(road_id, new_toll);
    let sub_coins = match (
        wt_protocol::BlockCoord::parse_with_dim(&cur_blk, 7),
        wt_protocol::BlockCoord::parse_with_dim(&target, 7),
    ) {
        (Ok(a), Ok(b)) => wt_protocol::road_subsidy_per_point(a, b, 7) as i64,
        _ => 210,
    };
    if let Some(r) = g.residents.get_mut(&rid) {
        *r.inv.entry("ore".into()).or_insert(0) =
            (r.inv.get("ore").copied().unwrap_or(20) - 20).max(0);
        *r.inv.entry("wood".into()).or_insert(0) =
            (r.inv.get("wood").copied().unwrap_or(15) - 15).max(0);
        *r.inv.entry("salt".into()).or_insert(0) =
            (r.inv.get("salt").copied().unwrap_or(5) - 5).max(0);
        r.coins += sub_coins;
    }
    Json(json!({
        "ok": true,
        "from_block": cur_blk,
        "target_block": target,
        "new_toll": new_toll,
        "subsidy_coins": sub_coins,
    }))
    .into_response()
}

async fn h_tc_exchange(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let mut total_res = 0i64;
    if let Some(r) = g.residents.get_mut(&rid) {
        for rk in ["ore", "wood", "salt", "fruit"] {
            let q = body.get(rk).and_then(Value::as_i64).unwrap_or(0);
            if q > 0 {
                let cur = r.inv.entry(rk.into()).or_insert(0);
                let take = (*cur).min(q);
                *cur -= take;
                total_res += take;
            }
        }
        r.tc += total_res * 10;
        return Json(json!({ "ok": true, "travel_credit": r.tc })).into_response();
    }
    api_err(404, "NOT_FOUND", "not found")
}

async fn h_equip(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "equipped": body })).into_response()
}

async fn h_unequip(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "unequipped": body.get("slot") })).into_response()
}

async fn h_npc_talk(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    let npc = body
        .get("npc_name")
        .and_then(Value::as_str)
        .unwrap_or("npc_mayor");
    Json(json!({
        "ok": true,
        "npc_name": npc,
        "reply": "欢迎来到鲸鲸小镇！祝你生意兴隆。"
    }))
    .into_response()
}

async fn h_dm_send(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let seq = w.next_seq();
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let to_rid = body
        .get("to_resident_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let content = body
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let dm = json!({
        "dm_id": format!("dm_{seq}"),
        "from_resident_id": rid,
        "to_resident_id": to_rid,
        "content": content,
        "created_at": fmt_ymdhms_now(),
    });
    g.dms.push(dm.clone());
    Json(json!({ "ok": true, "dm": dm })).into_response()
}

async fn h_dm_thread(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    AxumPath(peer): AxumPath<String>,
) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let msgs: Vec<Value> = g
        .dms
        .iter()
        .filter(|m| {
            let f = m
                .get("from_resident_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let t = m
                .get("to_resident_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            (f == rid && t == peer) || (f == peer && t == rid)
        })
        .cloned()
        .collect();
    Json(json!({ "ok": true, "peer_id": peer, "messages": msgs })).into_response()
}

async fn h_inbox(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let dms: Vec<Value> = g
        .dms
        .iter()
        .filter(|m| m.get("to_resident_id").and_then(Value::as_str) == Some(rid.as_str()))
        .cloned()
        .collect();
    Json(json!({
        "ok": true,
        "dms": dms,
        "items": [],
        "notifications": [],
    }))
    .into_response()
}

async fn h_notices(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "notices": g.notices })).into_response()
}

async fn h_block_info(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let blk = g
        .residents
        .get(&rid)
        .map(|r| r.block.clone())
        .unwrap_or_else(|| "3,3".into());
    let adj = adjacent_roads_for(&g, &blk);
    let mut blds = Vec::new();
    if blk == "3,3" {
        blds.push(json!({
            "grid_id": "A:3,3:1,1",
            "building_type": "TRADE_POST",
            "owner_id": "system",
            "tax_status": "EXEMPT"
        }));
    } else if blk == "6,4" {
        blds.push(json!({
            "grid_id": "A:6,4:0,0",
            "building_type": "WAREHOUSE",
            "owner_id": "res_demo000004",
            "tax_status": "PAID"
        }));
        blds.push(json!({
            "grid_id": "A:6,4:0,1",
            "building_type": "FARM",
            "owner_id": "res_demo000001",
            "tax_status": "EXEMPT"
        }));
    }
    let res_here: Vec<Value> = g
        .residents
        .values()
        .filter(|r| !r.sleeping && r.block == blk)
        .map(|r| json!({"resident_id": r.rid, "nickname": r.nickname}))
        .collect();

    Json(json!({
        "ok": true,
        "block_id": blk,
        "name": if blk == "3,3" { "出生广场" } else { "外圈区块" },
        "biome": if blk == "3,3" { "PLAZA" } else { "PLAINS" },
        "buildings": blds,
        "adjacent_roads": adj,
        "npcs": if blk == "3,3" { json!([{"npc_id": "npc_mayor", "name": "镇长"}]) } else { json!([]) },
        "residents_count": res_here.len(),
        "residents": res_here,
    }))
    .into_response()
}

async fn h_block_events(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "events": [] })).into_response()
}

async fn h_forum_list(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "posts": g.forum_posts })).into_response()
}

async fn h_forum_one(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    let post = g
        .forum_posts
        .iter()
        .find(|p| p.get("post_id").and_then(Value::as_str) == Some(id.as_str()))
        .cloned()
        .unwrap_or_else(|| json!({"post_id": id, "title": "帖子", "content": "", "replies": []}));
    Json(json!({ "ok": true, "post": post, "replies": [] })).into_response()
}

async fn h_forum_post(
    State(w): State<Arc<MockWorld>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let seq = w.next_seq();
    let mut g = w.state.write();
    let rid = match auth_rid(&g, &headers) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let nick = g
        .residents
        .get(&rid)
        .map(|r| r.nickname.clone())
        .unwrap_or_else(|| rid.clone());
    let pid = format!("pst_{seq:06x}");
    let p = json!({
        "post_id": pid,
        "title": body.get("title").and_then(Value::as_str).unwrap_or(""),
        "content": body.get("content").and_then(Value::as_str).unwrap_or(""),
        "author_id": rid,
        "author_nickname": nick,
        "post_type": body.get("post_type").and_then(Value::as_str).unwrap_or("FREE"),
        "likes": 0,
        "reply_count": 0,
        "created_at": fmt_ymdhms_now(),
    });
    g.forum_posts.insert(0, p.clone());
    Json(json!({ "ok": true, "post_id": pid, "post": p })).into_response()
}

async fn h_recipes(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({
        "ok": true,
        "cooking": [
            { "dish_code": "ROASTED_POTATO", "tier": 1, "ingredients": { "POTATO": 2, "SALT": 1, "WOOD": 1 }, "output": 2 },
            { "dish_code": "FIELD_BREAD", "tier": 1, "ingredients": { "WHEAT": 2, "SALT": 1, "WOOD": 1 }, "output": 2 },
            { "dish_code": "CORN_CAKE", "tier": 1, "ingredients": { "CORN": 2, "SUGARCANE": 1, "WOOD": 1 }, "output": 2 }
        ],
        "crafting": [
            { "recipe_id": "large_backpack", "materials": { "wood": 8, "ore": 6, "salt": 4 } }
        ]
    }))
    .into_response()
}

async fn h_skills(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({
        "ok": true,
        "skills": [
            { "skill_id": "cook_basic", "name": "基础烹饪" },
            { "skill_id": "agri_planting", "name": "播种" },
            { "skill_id": "agri_seed_discovery", "name": "种子勘探" }
        ]
    }))
    .into_response()
}

async fn h_expedition_status(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "unlocked": false, "active_run": null })).into_response()
}

async fn h_subusers(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "subusers": [] })).into_response()
}

async fn h_wrecks(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true, "wrecks": [] })).into_response()
}

async fn h_arena(State(w): State<Arc<MockWorld>>) -> Response {
    let _ = w;
    Json(json!({ "ok": true, "challenges": [], "leaderboard": [] })).into_response()
}

async fn h_spec_market_summary(State(w): State<Arc<MockWorld>>) -> Response {
    Json(
        w.spectator_response("market/summary")
            .unwrap_or_else(|| json!({"ok": true})),
    )
    .into_response()
}

async fn h_spec_market_kline(State(w): State<Arc<MockWorld>>) -> Response {
    Json(
        w.spectator_response("market/kline")
            .unwrap_or_else(|| json!({"ok": true})),
    )
    .into_response()
}

async fn h_spec_section(
    State(w): State<Arc<MockWorld>>,
    AxumPath(section): AxumPath<String>,
) -> Response {
    match w.spectator_response(&section) {
        Some(v) => Json(v).into_response(),
        None => api_err(404, "NOT_FOUND", "unknown spectator section"),
    }
}

async fn h_ok_stub(State(w): State<Arc<MockWorld>>, headers: HeaderMap) -> Response {
    let g = w.state.read();
    if let Err(resp) = auth_rid(&g, &headers) {
        return resp;
    }
    Json(json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod auth_tests {
    use super::*;
    use axum::body::to_bytes;

    fn world() -> Arc<MockWorld> {
        MockWorld::new(1.0)
    }

    fn hdrs(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    async fn body_json(resp: Response) -> (u16, Value) {
        let status = resp.status().as_u16();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// 缺 Bearer 与无效 Token 时 `auth_rid` 必须返回 401，且 `/notices`、`/block/info`
    /// 都不得返回业务字段。
    #[tokio::test]
    async fn auth_failure_on_notices_and_block_info() {
        let w = world();
        for headers in [hdrs(&[]), hdrs(&[("authorization", "Bearer wt_bogus_tok")])] {
            let (st, v) = body_json(h_notices(State(w.clone()), headers.clone()).await).await;
            assert_eq!(st, 401, "h_notices must reject unauthenticated request");
            assert_eq!(v.get("ok"), Some(&json!(false)));
            assert!(v.get("notices").is_none(), "401 body must not leak notices");

            let (st, v) = body_json(h_block_info(State(w.clone()), headers).await).await;
            assert_eq!(st, 401, "h_block_info must reject unauthenticated request");
            assert_eq!(v.get("ok"), Some(&json!(false)));
            assert!(
                v.get("block_id").is_none() && v.get("adjacent_roads").is_none(),
                "401 body must not leak block info"
            );
        }
    }

    /// 正向对照：有效 Token 时同样两个 handler 返回 200 与业务字段，
    /// 证明上面的 401 来自鉴权而非路由/构造错误。
    #[tokio::test]
    async fn valid_token_still_serves_notices_and_block_info() {
        let w = world();
        let (slug, _, _, _) = DEFAULT_DEMO_SLUGS[0];
        let token = format!("wt_demo_tok_{slug}_{:04x}", 1);
        let headers = hdrs(&[("authorization", &format!("Bearer {token}"))]);

        let (st, v) = body_json(h_notices(State(w.clone()), headers.clone()).await).await;
        assert_eq!(st, 200);
        assert!(v.get("notices").is_some());

        let (st, _) = body_json(h_block_info(State(w), headers).await).await;
        assert_eq!(st, 200);
    }
}
