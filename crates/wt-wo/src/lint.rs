//! Static offline Work-Order validator (`lint`), evidence checker, starter-locker ownership check,
//! and block-location state machine deduction.

use crate::expr::{section_for_namespace, CompiledAssertion, SnapshotSection};
use crate::types::{
    DeclaredStep, LintOptions, WoBudget, WorkOrder, KNOWN_BUDGET_FIELDS, KNOWN_TOP_FIELDS,
};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use wt_protocol::{
    build_http_request_with_dim, global_registry, BlockCoord, Bookend, CredentialStore,
    LocatedRule, Method, ParamType, ParsedGridId, VerbBuildError, VerbRegistry, VerbSpec,
};

/// Verbs whose effects are non-numeric / social / progression / state-toggle and therefore
/// do not require a numeric `post` assertion when a work order consists solely of them.
pub const POST_EXEMPT_VERBS: &[&str] = &[
    "arena_accept",
    "arena_cancel",
    "arena_challenge",
    "art_create",
    "art_rate",
    "broadcast",
    "cancel_listing",
    "discard",
    "dismantle",
    "dm",
    "equip",
    "expedition_craft",
    "expedition_deliver_cookie",
    "expedition_learn_recipe",
    "expedition_start",
    "expedition_step",
    "expedition_talk",
    "fashion_design",
    "forum_close",
    "forum_like",
    "forum_post",
    "forum_reply",
    "forum_unlock",
    "gather_batch_start",
    "gather_batch_submit",
    "gather_start",
    "grant",
    "inbox_dismiss",
    "landmark_config",
    "merchant_exam_start",
    "npc_talk",
    "reclaim_cancel",
    "reconnect_start",
    "skill_start",
    "subuser_ascend",
    "subuser_choose_perks",
    "subuser_dismantle",
    "subuser_train",
    "unequip",
    "warehouse_init",
    "warehouse_upgrade",
];

fn wo_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:WO|EX)-[0-9A-Za-z_\-]{3,48}$").unwrap())
}

/// Compiled external evidence regular expression (`EVIDENCE_RE`).
pub fn evidence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(lst_|mrc_|plt_|spd_|trf_|rcl_|wrc_|itm_|ske_|mch_|gch_|qst_|fp_|fr_|art_|out_|sub_|duel_|exp_|tid_|transfer_id=|dm[_ ]?\d|#\d+|alert|A:\d|starter:|WO-|EX-|tape:|ledger:|grid:|FACTS|\b[0-8],[0-8]\b)",
        )
        .unwrap()
    })
}

/// Validated & normalized step inside a [`LintReport`].
#[derive(Debug, Clone)]
pub struct LintStep {
    pub n: usize,
    pub verb: String,
    pub spec: VerbSpec,
    /// Canonicalized parameter map (with aliases resolved and `Resident` slugs resolved to `res_xxx`).
    pub args: Map<String, Value>,
    pub method: Method,
    pub path: String,
    pub body: Value,
}

impl LintStep {
    pub fn bookend(&self) -> Option<Bookend> {
        self.spec.bookend
    }

    pub fn is_core(&self) -> bool {
        self.spec.bookend.is_none()
    }

    pub fn referenced_grids(&self) -> Vec<String> {
        self.spec.referenced_grids(&self.args)
    }

    pub fn to_declared(&self) -> DeclaredStep {
        DeclaredStep {
            n: self.n,
            verb: self.verb.clone(),
            args: self.args.clone(),
        }
    }
}

/// Complete output of static [`lint_json`] / [`lint_order`] validation.
#[derive(Debug, Clone)]
pub struct LintReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub wo_id: Option<String>,
    pub acct: Option<String>,
    pub rid: Option<String>,
    pub deadline: Option<f64>,
    pub budget: WoBudget,
    pub budget_valid: bool,
    pub steps: Vec<LintStep>,
    pub pre: Vec<CompiledAssertion>,
    pub post: Vec<CompiledAssertion>,
    pub start_block: Option<String>,
}

impl LintReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn core_steps(&self) -> Vec<&LintStep> {
        self.steps.iter().filter(|s| s.is_core()).collect()
    }

    /// Collect all grid IDs referenced across `pre`, `post`, and `steps` (for receipt snapshot trimming).
    pub fn all_referenced_grids(&self) -> BTreeSet<String> {
        let mut grids = BTreeSet::new();
        for a in self.pre.iter().chain(self.post.iter()) {
            for p in &a.paths {
                if matches!(p.root.as_str(), "wh" | "grid") {
                    if let Some(gid) = p.segments.first().and_then(|s| s.as_str()) {
                        grids.insert(gid.to_string());
                    }
                }
            }
        }
        for s in &self.steps {
            for gid in s.referenced_grids() {
                grids.insert(gid);
            }
        }
        grids
    }
}

/// Referenced listing / merchant / subuser IDs extracted from assertions and core steps.
#[derive(Debug, Clone, Default)]
pub struct ReferencedIds {
    pub listings: BTreeSet<String>,
    pub merchants: BTreeSet<String>,
    pub subusers: BTreeSet<String>,
}

impl LintReport {
    /// Extract specific entity IDs (`listing`, `merchant`, `subusers`) needed for targeted snapshot queries.
    pub fn referenced_ids(&self) -> ReferencedIds {
        let mut refs = ReferencedIds::default();
        for a in self.pre.iter().chain(self.post.iter()) {
            for p in &a.paths {
                if let Some(id) = p.segments.first().and_then(|s| s.as_str()) {
                    match p.root.as_str() {
                        "listing" => {
                            refs.listings.insert(id.to_string());
                        }
                        "merchant" => {
                            refs.merchants.insert(id.to_string());
                        }
                        "subusers" => {
                            refs.subusers.insert(id.to_string());
                        }
                        _ => {}
                    }
                }
            }
        }
        for s in self.core_steps() {
            match s.verb.as_str() {
                "fill" => {
                    if let Some(lid) = s.args.get("listing").and_then(Value::as_str) {
                        refs.listings.insert(lid.to_string());
                    }
                }
                "bid" | "fulfill" => {
                    if let Some(oid) = s.args.get("order").and_then(Value::as_str) {
                        refs.merchants.insert(oid.to_string());
                    }
                }
                "subuser_train" | "subuser_ascend" | "subuser_choose_perks"
                | "subuser_dismantle" => {
                    if let Some(sid) = s.args.get("subuser").and_then(Value::as_str) {
                        refs.subusers.insert(sid.to_string());
                    }
                }
                _ => {}
            }
        }
        refs
    }

    /// Compute the minimal set of [`SnapshotSection`]s required to evaluate `pre`/`post` and guards.
    pub fn needed_sections(&self, cred_store: &CredentialStore) -> BTreeSet<SnapshotSection> {
        let mut need = BTreeSet::new();
        for a in self.pre.iter().chain(self.post.iter()) {
            for root in a.roots() {
                if let Some(sec) = section_for_namespace(&root) {
                    need.insert(sec);
                }
            }
            for p in &a.paths {
                if p.root == "me" {
                    if let Some(field) = p.segments.first().and_then(|s| s.as_str()) {
                        if matches!(
                            field,
                            "exam_sec" | "merchant_banned" | "auto_pay_tax" | "picky"
                        ) {
                            need.insert(SnapshotSection::MeFull);
                        }
                    }
                }
            }
        }

        let core = self.core_steps();
        let mut move_count = 0usize;
        for s in &core {
            match s.verb.as_str() {
                "plant" => {
                    need.insert(SnapshotSection::Seeds);
                    need.insert(SnapshotSection::Grids);
                    need.insert(SnapshotSection::Plots);
                }
                "fill" => {
                    need.insert(SnapshotSection::Listings);
                }
                "bid" => {
                    need.insert(SnapshotSection::Merchants);
                    need.insert(SnapshotSection::MeFull);
                }
                "fulfill" => {
                    need.insert(SnapshotSection::MeFull);
                }
                "move" => {
                    move_count += 1;
                    need.insert(SnapshotSection::Roads);
                }
                "repair" => {
                    need.insert(SnapshotSection::Roads);
                }
                "list" => {
                    if s.args.get("side").and_then(Value::as_str) == Some("SELL_GRID") {
                        need.insert(SnapshotSection::Grids);
                    }
                }
                "transfer_grid" => {
                    need.insert(SnapshotSection::Grids);
                    let is_team = s
                        .args
                        .get("to")
                        .and_then(Value::as_str)
                        .map_or(false, |to| cred_store.is_team_rid(to));
                    if !is_team {
                        need.insert(SnapshotSection::TransfersIn);
                    }
                }
                "subuser_train" | "subuser_ascend" | "subuser_choose_perks"
                | "subuser_dismantle" => {
                    need.insert(SnapshotSection::Subusers);
                }
                _ => {}
            }
        }
        if move_count >= 2 {
            need.insert(SnapshotSection::RoadsAll);
        }
        need
    }
}

/// Validate a typed [`WorkOrder`] using the global [`VerbRegistry`].
pub fn lint_order(
    wo: &WorkOrder,
    file_path: Option<&Path>,
    cred_store: &CredentialStore,
    opts: &LintOptions,
) -> LintReport {
    lint_json(&wo.to_value(), file_path, cred_store, opts)
}

/// Validate a raw JSON work-order value using the global [`VerbRegistry`].
pub fn lint_json(
    wo: &Value,
    file_path: Option<&Path>,
    cred_store: &CredentialStore,
    opts: &LintOptions,
) -> LintReport {
    lint_with_registry(wo, file_path, cred_store, opts, global_registry())
}

/// Validate a raw JSON work-order value against an explicit [`VerbRegistry`].
pub fn lint_with_registry(
    wo: &Value,
    file_path: Option<&Path>,
    cred_store: &CredentialStore,
    opts: &LintOptions,
    registry: &VerbRegistry,
) -> LintReport {
    let started = std::time::Instant::now();
    let mut rep = LintReport {
        errors: Vec::new(),
        warnings: Vec::new(),
        wo_id: None,
        acct: None,
        rid: None,
        deadline: None,
        budget: WoBudget::default(),
        budget_valid: false,
        steps: Vec::new(),
        pre: Vec::new(),
        post: Vec::new(),
        start_block: None,
    };

    let Some(obj) = wo.as_object() else {
        rep.errors
            .push("工单顶层必须是映射（id/acct/deadline/why/budget/pre/do/post）".to_string());
        return rep;
    };

    let now = opts.now_epoch_sec.unwrap_or_else(crate::types::now_epoch_f64);

    // 1. Strict top-level field whitelist
    let allowed_top: HashSet<&str> = KNOWN_TOP_FIELDS.iter().copied().collect();
    for k in obj.keys() {
        if !allowed_top.contains(k.as_str()) {
            rep.errors.push(format!(
                "未知顶层字段 {k:?}（允许：{}）",
                KNOWN_TOP_FIELDS.join(", ")
            ));
        }
    }

    // 2. `id`
    match obj.get("id").and_then(Value::as_str) {
        Some(wid) if wo_id_re().is_match(wid) => {
            rep.wo_id = Some(wid.to_string());
            if let Some(p) = file_path {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if stem != wid {
                        rep.warnings.push(format!(
                            "文件名 {} 与 id {wid} 不一致",
                            p.file_name().and_then(|n| n.to_str()).unwrap_or(stem)
                        ));
                    }
                }
            }
        }
        _ => {
            rep.errors
                .push("id 必须形如 WO-1204-007 / EX-1204-003".to_string());
        }
    }

    // 3. `acct` & `resident_id`
    match obj.get("acct").and_then(Value::as_str) {
        Some(acct) if !acct.trim().is_empty() => {
            let trimmed = acct.trim();
            rep.acct = Some(trimmed.to_string());
            let resolved_rid = cred_store
                .get(trimmed)
                .ok()
                .and_then(|c| c.resident_id);
            if let Some(rid) = resolved_rid {
                rep.rid = Some(rid);
            } else {
                rep.errors.push(format!(
                    "acct {trimmed:?} 在凭证目录里不存在或缺 resident_id"
                ));
            }
        }
        _ => {
            rep.errors.push("acct 必须是 1 个账号 slug".to_string());
        }
    }

    // 4. `deadline`
    match obj.get("deadline").ok_or_else(|| "missing".to_string()).and_then(parse_deadline) {
        Ok(dl) => {
            rep.deadline = Some(dl);
            if dl <= now {
                rep.errors
                    .push("deadline 已过：过期工单作废，不得补做".to_string());
            } else if dl - now > 24.0 * 3600.0 {
                rep.warnings.push(
                    "deadline 超过 24 小时：工单宜短，过夜的状态多半已变".to_string(),
                );
            }
        }
        Err(_) => {
            rep.errors.push(
                "deadline 必须是 ISO 时间（如 2026-12-04T09:30）或 epoch 秒".to_string(),
            );
        }
    }

    // 5. `why`
    let why_str = match obj.get("why").and_then(Value::as_str) {
        Some(w) if !w.trim().is_empty() => w,
        _ => {
            rep.errors
                .push("why 必须写一句话，并引用证据 id".to_string());
            ""
        }
    };

    // 6. `note` (optional string)
    if let Some(note_val) = obj.get("note") {
        if !note_val.is_null() && !note_val.is_string() {
            rep.errors.push("note 必须是字符串文本".to_string());
        }
    }

    // 7. `budget`
    match obj.get("budget").and_then(Value::as_object) {
        Some(bmap) => {
            let mut b_ok = true;
            for &bk in KNOWN_BUDGET_FIELDS {
                match bmap.get(bk) {
                    Some(v) if !v.is_boolean() && v.as_i64().map_or(false, |n| n >= 0) => {
                        let n = v.as_i64().unwrap();
                        match bk {
                            "coins" => rep.budget.coins = n,
                            "toll" => rep.budget.toll = n,
                            "moves" => rep.budget.moves = n,
                            _ => {}
                        }
                    }
                    _ => {
                        b_ok = false;
                        rep.errors.push(format!("budget.{bk} 必须是非负整数"));
                    }
                }
            }
            let allowed_b: HashSet<&str> = KNOWN_BUDGET_FIELDS.iter().copied().collect();
            let mut extras: Vec<&str> = bmap
                .keys()
                .map(String::as_str)
                .filter(|k| !allowed_b.contains(*k))
                .collect();
            extras.sort_unstable();
            if !extras.is_empty() {
                b_ok = false;
                rep.errors
                    .push(format!("budget 未知字段 {extras:?}"));
            }
            rep.budget_valid = b_ok;
        }
        None => {
            rep.errors
                .push("budget 必须是 {coins: N, toll: N, moves: N}".to_string());
        }
    }

    // 8. `do` steps & VerbRegistry parameter validation
    let wo_id_for_build = rep
        .wo_id
        .clone()
        .unwrap_or_else(|| "WO-LINT".to_string());
    parse_and_validate_steps(
        obj.get("do"),
        &wo_id_for_build,
        cred_store,
        opts,
        registry,
        &mut rep,
    );

    // 9. Core step limits & `wake`/`sleep` bookend rules
    let core_count = rep.steps.iter().filter(|s| s.is_core()).count();
    let non_move_core_count = rep
        .steps
        .iter()
        .filter(|s| s.is_core() && s.verb != "move")
        .count();
    if non_move_core_count > opts.max_non_move_core_steps {
        rep.errors.push(format!(
            "核心业务动作 {non_move_core_count} 步，超过上限 {}：拆成多张工单",
            opts.max_non_move_core_steps
        ));
    } else if core_count > opts.max_total_core_steps {
        rep.errors.push(format!(
            "含移动在内的核心动作共 {core_count} 步（move 计入 {} 步总上限），超过上限 {}：请将长途移动拆成多张工单",
            opts.max_total_core_steps, opts.max_total_core_steps
        ));
    }

    let total_steps = rep.steps.len();
    for s in &rep.steps {
        if s.bookend() == Some(Bookend::First) && s.n != 1 {
            rep.errors.push("wake 只能放在第 1 步".to_string());
        }
        if s.bookend() == Some(Bookend::Last) && s.n != total_steps {
            rep.errors.push("sleep 只能放在最后 1 步".to_string());
        }
    }

    // 10. `pre` and `post` assertions
    let pre_val = obj.get("pre");
    let post_val = obj.get("post");
    let pre_valid_arr = pre_val.map_or(true, |v| v.is_null() || v.is_array());
    let post_valid_arr = post_val.map_or(true, |v| v.is_null() || v.is_array());
    if !pre_valid_arr || !post_valid_arr {
        rep.errors
            .push("pre / post 必须是断言字符串列表".to_string());
    } else {
        if let Some(arr) = pre_val.and_then(Value::as_array) {
            for (idx, item) in arr.iter().enumerate() {
                let n = idx + 1;
                match item.as_str() {
                    Some(src) if !src.trim().is_empty() => {
                        match CompiledAssertion::compile(src, false) {
                            Ok(ca) => rep.pre.push(ca),
                            Err(e) => rep.errors.push(format!("pre 第 {n} 条：{src:?} → {e}")),
                        }
                    }
                    _ => rep.errors.push(format!("pre 第 {n} 条：断言必须是字符串")),
                }
            }
        }
        if let Some(arr) = post_val.and_then(Value::as_array) {
            for (idx, item) in arr.iter().enumerate() {
                let n = idx + 1;
                match item.as_str() {
                    Some(src) if !src.trim().is_empty() => {
                        match CompiledAssertion::compile(src, true) {
                            Ok(ca) => rep.post.push(ca),
                            Err(e) => rep.errors.push(format!("post 第 {n} 条：{src:?} → {e}")),
                        }
                    }
                    _ => rep.errors.push(format!("post 第 {n} 条：断言必须是字符串")),
                }
            }
        }
    }

    // Check mandatory `post` unless all core steps are post-exempt
    let has_core = rep.steps.iter().any(|s| s.is_core());
    if has_core && rep.post.is_empty() {
        let all_exempt = rep
            .steps
            .iter()
            .filter(|s| s.is_core())
            .all(|s| is_step_post_exempt(s, opts));
        if !all_exempt {
            rep.errors.push(
                "有动作就必须有 post 断言：写清楚执行后什么数字该变多少".to_string(),
            );
        }
    }

    // 11. External evidence check (`EVIDENCE_RE` with team coinless `transfer` exemption)
    let needs_evidence = rep.steps.iter().any(|s| {
        if !s.spec.evidence {
            return false;
        }
        if s.verb == "transfer" {
            let has_coins = s
                .args
                .get("coins")
                .and_then(Value::as_i64)
                .map_or(false, |c| c > 0);
            let to_team = s
                .args
                .get("to")
                .and_then(Value::as_str)
                .map_or(false, |rid| cred_store.is_team_rid(rid));
            if !has_coins && to_team {
                return false;
            }
        }
        true
    });
    if needs_evidence && !evidence_re().is_match(why_str) {
        rep.errors.push(
            "含花钱/对外/移动类动作：why 必须引用证据 id（lst_/mrc_/dm 编号/#内线号/地块/tape:...）"
                .to_string(),
        );
    }

    // 12. Personal starter locker ownership check (`starter:<rid>`)
    if let Some(my_rid) = rep.rid.as_deref() {
        let my_starter = format!("starter:{my_rid}");
        let my_acct = rep.acct.as_deref().unwrap_or("");
        for s in &rep.steps {
            for gid in s.referenced_grids() {
                if gid.starts_with("starter:") && gid != my_starter {
                    rep.errors.push(format!(
                        "第 {} 步 {} ({gid})：个人储物柜仅限本人存取，本工单账号是 {my_acct}（{my_rid}）——这类单子游戏规则上就执行不了",
                        s.n, s.verb
                    ));
                }
            }
        }
    }

    // 13. Block-location state machine deduction & `budget.moves` check
    rep.start_block = rep.pre.iter().find_map(CompiledAssertion::extract_me_block_eq);
    if let Some(sb) = rep.start_block.as_deref() {
        if BlockCoord::parse_with_dim(sb, opts.grid_dim).is_err() {
            rep.errors.push(format!(
                "pre 中 me.block == {sb:?} 超出 {}x{} 地图范围",
                opts.grid_dim, opts.grid_dim
            ));
        }
    }

    let mut cur_block = rep.start_block.clone();
    let mut moves: i64 = 0;

    for s in &mut rep.steps {
        if !s.is_core() {
            continue;
        }
        let grids = s.referenced_grids();
        let need_presence = s.spec.located == LocatedRule::Always
            || (s.spec.located == LocatedRule::IfGrid && !grids.is_empty());

        if need_presence {
            match cur_block.as_deref() {
                None => {
                    rep.errors.push(format!(
                        "第 {} 步 {} 要求人在对应区块：pre 里必须写 me.block == \"X,Y\"",
                        s.n, s.verb
                    ));
                }
                Some(cur) => {
                    for g in &grids {
                        if let Some(gb) = resolve_grid_block_str(g, opts) {
                            if gb != cur {
                                rep.errors.push(format!(
                                    "第 {} 步 {}：{g} 在 {gb}，但按工单此时人在 {cur}",
                                    s.n, s.verb
                                ));
                            }
                        }
                    }
                }
            }
        }

        if s.spec.located == LocatedRule::Road {
            let has_to = s.args.get("to").and_then(Value::as_str).is_some();
            let has_road = s.args.get("road").and_then(Value::as_str).is_some();
            if !has_to && !has_road {
                rep.errors.push(format!(
                    "第 {} 步 {}：必须传 to（相邻目标区块）或 road",
                    s.n, s.verb
                ));
            } else if cur_block.is_none() {
                rep.errors.push(format!(
                    "第 {} 步 {} 要求人在道路一端：pre 里必须写 me.block == \"X,Y\"",
                    s.n, s.verb
                ));
            } else if let Some(cur) = cur_block.as_deref() {
                if let Some(road_str) = s
                    .args
                    .get("road")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    let ends: Vec<&str> = road_str.split("__").collect();
                    if ends.len() == 2 && !ends.contains(&cur) {
                        rep.errors.push(format!(
                            "第 {} 步 {}：道路 {road_str} 的两端是 {}，但按工单此时人在 {cur}",
                            s.n,
                            s.verb,
                            ends.join(" / ")
                        ));
                    } else if ends.len() == 2 && !has_to {
                        let derived_to = if ends[0] == cur { ends[1] } else { ends[0] };
                        s.args.insert("to".into(), json!(derived_to));
                        if let Some(bm) = s.body.as_object_mut() {
                            bm.insert("target_block".into(), json!(derived_to));
                        }
                    }
                } else if let Some(to_str) = s.args.get("to").and_then(Value::as_str) {
                    if let (Ok(c1), Ok(c2)) = (
                        BlockCoord::parse_with_dim(cur, opts.grid_dim),
                        BlockCoord::parse_with_dim(to_str, opts.grid_dim),
                    ) {
                        if !c1.is_adjacent(c2) {
                            rep.errors.push(format!(
                                "第 {} 步 {}：{cur} 与 {to_str} 不相邻",
                                s.n, s.verb
                            ));
                        }
                    }
                }
            }
        }

        if s.verb == "move" {
            moves += 1;
            if let Some(to_blk) = s.args.get("to").and_then(Value::as_str) {
                cur_block = Some(to_blk.to_string());
            }
        }

        if s.verb == "fill"
            && !s.args.contains_key("max_price")
            && !s.args.contains_key("min_price")
        {
            rep.warnings.push(format!(
                "第 {} 步 fill 没给 max_price/min_price：执行时会按挂单方向强制检查",
                s.n
            ));
        }
    }

    if rep.budget_valid && moves > rep.budget.moves {
        rep.errors.push(format!(
            "工单含 {moves} 次移动，超过 budget.moves={}",
            rep.budget.moves
        ));
    }

    emit_lint_metrics(&rep, started.elapsed().as_secs_f64() * 1000.0);
    rep
}

/// Emit a structured lint summary so every `lint_order` / `lint_with_registry`
/// call is observable (order id, rule/step counts, first failing step, duration).
fn emit_lint_metrics(rep: &LintReport, elapsed_ms: f64) {
    let failed_step = rep
        .errors
        .iter()
        .find_map(|e| step_index_from_error(e))
        .map(|n| n.to_string())
        .unwrap_or_default();
    tracing::info!(
        target: "wt_wo::lint",
        wo_id = rep.wo_id.as_deref().unwrap_or(""),
        acct = rep.acct.as_deref().unwrap_or(""),
        ok = rep.is_ok(),
        errors = rep.errors.len(),
        warnings = rep.warnings.len(),
        steps = rep.steps.len(),
        failed_step = %failed_step,
        elapsed_ms = elapsed_ms,
    );
}

/// Best-effort extraction of the 1-based step index from a lint error message
/// (messages are formatted as `第 {n} 步 ...`).
fn step_index_from_error(msg: &str) -> Option<usize> {
    let rest = msg.strip_prefix("第 ")?.split_once(" 步")?.0;
    rest.parse::<usize>().ok()
}

fn is_step_post_exempt(step: &LintStep, opts: &LintOptions) -> bool {
    if POST_EXEMPT_VERBS.contains(&step.verb.as_str())
        || opts.extra_post_exempt_verbs.contains(&step.verb)
    {
        return true;
    }
    if step.verb == "transfer"
        && (step.args.contains_key("item")
            || step.args.contains_key("artwork")
            || step.args.contains_key("outfit")
            || step.args.contains_key("subuser"))
    {
        return true;
    }
    if step.verb == "list" {
        if let Some(side) = step.args.get("side").and_then(Value::as_str) {
            if side.starts_with("SELL_") {
                return true;
            }
        }
    }
    false
}

fn resolve_grid_block_str(grid_id: &str, opts: &LintOptions) -> Option<String> {
    if grid_id.starts_with("starter:") {
        return Some(opts.spawn_block.clone());
    }
    ParsedGridId::parse_with_dim(grid_id, opts.grid_dim)
        .ok()
        .map(|p| p.block(opts.grid_dim).to_string())
}

fn parse_and_validate_steps(
    do_val: Option<&Value>,
    wo_id: &str,
    cred_store: &CredentialStore,
    opts: &LintOptions,
    registry: &VerbRegistry,
    rep: &mut LintReport,
) {
    let Some(arr) = do_val.and_then(Value::as_array) else {
        rep.errors.push("do 必须是非空列表".to_string());
        return;
    };
    if arr.is_empty() {
        rep.errors.push("do 必须是非空列表".to_string());
        return;
    }

    for (idx, item) in arr.iter().enumerate() {
        let step_n = idx + 1;
        let Some(step_obj) = item.as_object() else {
            rep.errors
                .push(format!("do 第 {step_n} 项必须是「动词: {{参数}}」的单键映射"));
            continue;
        };
        if step_obj.len() != 1 {
            rep.errors
                .push(format!("do 第 {step_n} 项必须是「动词: {{参数}}」的单键映射"));
            continue;
        }
        let (verb, raw_args_val) = step_obj.iter().next().expect("len == 1");
        let Some(spec) = registry.get(verb) else {
            rep.errors
                .push(format!("do 第 {step_n} 项：未知动词 {verb:?}"));
            continue;
        };

        let raw_map = match raw_args_val {
            Value::Null => Map::new(),
            Value::Object(m) => m.clone(),
            _ => {
                rep.errors
                    .push(format!("do 第 {step_n} 项 {verb}：参数必须是映射"));
                continue;
            }
        };

        // Pre-clean legacy harmless aliases (`eat.src="me"`, `gather_batch_start.grids`, `expedition_start.benches`)
        let cleaned_args = preclean_step_aliases(verb, raw_map);
        let canonical_args = canonicalize_args(&spec, &cleaned_args, cred_store);

        match build_http_request_with_dim(
            &spec,
            &cleaned_args,
            wo_id,
            step_n,
            cred_store,
            opts.grid_dim,
        ) {
            Ok((method, path, body)) => {
                rep.steps.push(LintStep {
                    n: step_n,
                    verb: verb.clone(),
                    spec,
                    args: canonical_args,
                    method,
                    path,
                    body,
                });
            }
            Err(VerbBuildError::ArgsNotObject { .. }) => {
                rep.errors
                    .push(format!("do 第 {step_n} 项 {verb}：参数必须是映射"));
            }
            Err(VerbBuildError::Validation { reasons, .. }) => {
                for r in reasons {
                    if r.contains("格式") && !r.contains("参数必须是值") {
                        rep.errors.push(format!(
                            "第 {step_n} 步 {verb}：{r}——参数必须是值，不是描述"
                        ));
                    } else {
                        rep.errors.push(format!("第 {step_n} 步 {verb}：{r}"));
                    }
                }
                // Still push step so step-count / bookend / post checks run in the same pass
                rep.steps.push(LintStep {
                    n: step_n,
                    verb: verb.clone(),
                    method: spec.method.clone(),
                    path: spec.path.clone(),
                    spec,
                    args: canonical_args,
                    body: json!({}),
                });
            }
        }
    }
}

fn preclean_step_aliases(verb: &str, mut args: Map<String, Value>) -> Map<String, Value> {
    match verb {
        "eat" => {
            if let Some(v) = args.remove("code") {
                args.entry("food").or_insert(v);
            }
            if let Some(v) = args.remove("count") {
                args.entry("qty").or_insert(v);
            }
            if let Some(v) = args.remove("grid") {
                args.entry("src").or_insert(v);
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
        }
        "list" => {
            if let Some(v) = args.remove("grid_id") {
                args.entry("grid").or_insert(v);
            }
            if let Some(v) = args.remove("item_id") {
                args.entry("item").or_insert(v);
            }
            if let Some(v) = args.remove("outfit_id") {
                args.entry("outfit").or_insert(v);
            }
            if let Some(v) = args.remove("subuser_id") {
                args.entry("subuser").or_insert(v);
            }
            if let Some(v) = args.remove("target_grid_id") {
                args.entry("target").or_insert(v);
            }
            if args.get("side").and_then(Value::as_str) == Some("SELL_OUTFIT")
                && !args.contains_key("outfit")
            {
                if let Some(s) = args.get("item").and_then(Value::as_str) {
                    if s.starts_with("out_") {
                        let v = args.remove("item").unwrap();
                        args.insert("outfit".into(), v);
                    }
                }
            }
        }
        "transfer" => {
            if let Some(v) = args.remove("item_id") {
                args.entry("item").or_insert(v);
            }
            if let Some(v) = args.remove("outfit_id") {
                args.entry("outfit").or_insert(v);
            }
            if let Some(v) = args.remove("subuser_id") {
                args.entry("subuser").or_insert(v);
            }
        }
        "build" => {
            if let Some(v) = args.remove("grid_id") {
                args.entry("grid").or_insert(v);
            }
            if let Some(v) = args.remove("source_grid_id") {
                args.entry("src").or_insert(v);
            }
            if let Some(arr) = args.get("src").and_then(Value::as_array).cloned() {
                args.remove("src");
                args.entry("source_grid_ids")
                    .or_insert(Value::Array(arr));
            }
        }
        "warehouse_upgrade" => {
            if let Some(v) = args.remove("grid_id") {
                args.entry("grid").or_insert(v);
            }
            if let Some(v) = args.remove("source_grid_id") {
                args.entry("src").or_insert(v);
            }
        }
        "landmark_config" => {
            if let Some(v) = args.remove("grid_id") {
                args.entry("grid").or_insert(v);
            }
        }
        "gather_batch_start" => {
            if let Some(v) = args.remove("grids") {
                args.entry("target_grid_ids").or_insert(v);
            }
        }
        "expedition_start" => {
            if let Some(v) = args.remove("benches") {
                args.entry("bench").or_insert(v);
            }
        }
        _ => {}
    }
    args
}

fn canonicalize_args(
    spec: &VerbSpec,
    raw_args: &Map<String, Value>,
    cred_store: &CredentialStore,
) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in raw_args {
        if v.is_null() {
            continue;
        }
        if let Some(ps) = spec.find_param(k) {
            let norm_v = match (&ps.param_type, v) {
                (ParamType::Resident, Value::String(s)) => cred_store
                    .resolve_resident(s)
                    .map(Value::String)
                    .unwrap_or_else(|| v.clone()),
                (ParamType::Code, Value::String(s)) if spec.name == "eat" => {
                    Value::String(s.trim().to_ascii_uppercase())
                }
                (ParamType::Quality | ParamType::Resource, Value::String(s)) => {
                    Value::String(s.trim().to_ascii_uppercase())
                }
                _ => v.clone(),
            };
            out.insert(ps.name.clone(), norm_v);
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    for ps in &spec.params {
        if !out.contains_key(&ps.name) {
            if let Some(def) = &ps.default {
                out.insert(ps.name.clone(), def.clone());
            }
        }
    }
    out
}

/// Parse a `deadline` field accepting RFC3339, local ISO-8601 (`YYYY-MM-DDTHH:MM(:SS)`), or epoch seconds.
pub fn parse_deadline(val: &Value) -> Result<f64, String> {
    if val.is_boolean() {
        return Err("bool is not a valid deadline".to_string());
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() {
            return Ok(f);
        }
    }
    let Some(raw_str) = val.as_str() else {
        return Err(format!("invalid deadline type {val}"));
    };
    let mut s = raw_str.trim().to_string();
    if s.is_empty() {
        return Err("empty deadline".to_string());
    }
    if !s.contains('T') && s.contains(' ') {
        s = s.replacen(' ', "T", 1);
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(&s) {
        return Ok(dt.timestamp_millis() as f64 / 1000.0);
    }

    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(&s, fmt) {
            if let Some(local_dt) = Local.from_local_datetime(&ndt).earliest() {
                return Ok(local_dt.timestamp_millis() as f64 / 1000.0);
            }
            return Ok(ndt.and_utc().timestamp_millis() as f64 / 1000.0);
        }
    }

    if let Ok(nd) = NaiveDate::parse_from_str(&s, "%Y-%m-%d") {
        if let Some(ndt) = nd.and_hms_opt(0, 0, 0) {
            if let Some(local_dt) = Local.from_local_datetime(&ndt).earliest() {
                return Ok(local_dt.timestamp_millis() as f64 / 1000.0);
            }
        }
    }

    Err(format!("invalid deadline format {raw_str:?}"))
}
