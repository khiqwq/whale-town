//! Magpie plugin settings generator (`magpie_settings.py` Rust port) with Windows `CREATE_NO_WINDOW`.
//!
//! Strictly checks whether Magpie actually has `magpie-agent-mingyue` installed (`in_use()`)
//! before touching `settings.gen.js` unless `MINGYUE_MAGPIE_SETTINGS_JS` is explicitly set.

use crate::config::MagpieModelInfo;
use crate::util::{configure_no_window_std, home_dir, read_json_file, which_bin};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use wt_wo::atomic_write_str;

const MAX_SETTINGS: usize = 24;
const MAX_OPTIONS: usize = 24;
const EFFORT_VALUES: &[(&str, &str)] = &[
    ("low", "low · 快、省"),
    ("medium", "medium"),
    ("high", "high · 更仔细"),
    ("max", "max · 最仔细、最慢"),
];

fn sync_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn special_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)cc-format|auto review|priority|ultrafast|lightning|\bfast\b|^swe-")
            .expect("valid special model regex")
    })
}

fn key_ok_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}$").expect("valid key regex"))
}

fn non_slug_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9_-]+").expect("valid slug regex"))
}

/// Normalize `lid` into a valid Magpie setting key (`[a-z0-9_-]`).
pub fn magpie_slug(lid: &str) -> String {
    let lowered = lid.to_lowercase();
    let replaced = non_slug_re().replace_all(&lowered, "-");
    let trimmed = replaced.trim_matches(|c| c == '-' || c == '_');
    let clipped: String = trimmed.chars().take(40).collect();
    if clipped != lid || clipped.is_empty() {
        let mut hasher = Sha256::new();
        hasher.update(lid.as_bytes());
        let short_hex = hex::encode(&hasher.finalize()[..3]);
        let prefix = if clipped.is_empty() { "agent" } else { &clipped };
        format!("{prefix}-{short_hex}")
    } else {
        clipped
    }
}

pub fn plugins_file() -> PathBuf {
    if let Some(v) = std::env::var_os("MINGYUE_MAGPIE_PLUGINS").filter(|s| !s.is_empty()) {
        return PathBuf::from(v);
    }
    home_dir().join(".config").join("magpie").join("plugins.json")
}

pub fn magpie_bin() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("MINGYUE_MAGPIE_BIN").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(v));
    }
    which_bin("magpie")
}

fn norm_path(p: &Path) -> String {
    let abs = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let s = abs.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

pub fn in_use(plugin_dir: &Path) -> bool {
    let Some(doc) = read_json_file(&plugins_file()) else {
        return false;
    };
    let Some(arr) = doc.get("plugins").and_then(Value::as_array) else {
        return false;
    };
    let want = norm_path(plugin_dir);
    arr.iter().any(|item| {
        item.get("spec")
            .and_then(Value::as_str)
            .filter(|s| Path::new(s).is_absolute() || s.starts_with('.'))
            .map(|s| norm_path(Path::new(s)) == want)
            .unwrap_or(false)
    })
}

fn model_short_name(m: &MagpieModelInfo) -> String {
    let raw = if m.name.is_empty() { &m.id } else { &m.name };
    let head = raw.split(" · ").next().unwrap_or("").trim();
    if head.is_empty() {
        m.id.clone()
    } else {
        head.to_string()
    }
}

fn model_label(m: &MagpieModelInfo) -> String {
    let raw = if m.name.is_empty() { &m.id } else { &m.name };
    raw.replace(" · routing group", " · 路由组")
}

fn is_group_id(id: &str) -> bool {
    id.starts_with("group/") || id.starts_with("auto/")
}

pub fn model_options(
    models: &[MagpieModelInfo],
    chosen: &[String],
    limit: usize,
) -> Vec<(String, String)> {
    let valid: Vec<&MagpieModelInfo> = models
        .iter()
        .filter(|m| !m.id.trim().is_empty() && !m.id.contains('\n') && !m.id.contains('\r'))
        .collect();
    let by_id: BTreeMap<&str, &MagpieModelInfo> =
        valid.iter().map(|m| (m.id.as_str(), *m)).collect();

    let mut pick_order: Vec<String> = Vec::new();
    let mut pick: BTreeMap<String, &MagpieModelInfo> = BTreeMap::new();
    for m in &valid {
        let nm = model_short_name(m);
        match pick.get(&nm) {
            None => {
                pick_order.push(nm.clone());
                pick.insert(nm, *m);
            }
            Some(cur) if is_group_id(&m.id) && !is_group_id(&cur.id) => {
                pick.insert(nm, *m);
            }
            _ => {}
        }
    }

    let ordered_picks: Vec<&MagpieModelInfo> =
        pick_order.iter().filter_map(|k| pick.get(k).copied()).collect();
    let group: Vec<&MagpieModelInfo> = ordered_picks
        .iter()
        .copied()
        .filter(|m| is_group_id(&m.id))
        .collect();
    let plain: Vec<&MagpieModelInfo> = ordered_picks
        .iter()
        .copied()
        .filter(|m| !is_group_id(&m.id) && !special_re().is_match(&model_short_name(m)))
        .collect();
    let odd: Vec<&MagpieModelInfo> = ordered_picks
        .iter()
        .copied()
        .filter(|m| !is_group_id(&m.id) && special_re().is_match(&model_short_name(m)))
        .collect();

    let mut out: Vec<&MagpieModelInfo> = group
        .into_iter()
        .chain(plain)
        .chain(odd)
        .take(limit)
        .collect();

    let mut seen_chosen = HashSet::new();
    let keep: Vec<&MagpieModelInfo> = chosen
        .iter()
        .filter(|c| seen_chosen.insert(c.as_str()))
        .filter_map(|c| by_id.get(c.as_str()).copied())
        .collect();

    for m in &keep {
        if out.iter().any(|x| x.id == m.id) {
            continue;
        }
        if out.len() >= limit {
            if let Some(pos) = out
                .iter()
                .rposition(|x| !keep.iter().any(|k| k.id == x.id))
            {
                out.remove(pos);
            } else {
                continue;
            }
        }
        out.push(*m);
    }

    out.into_iter()
        .map(|m| (m.id.clone(), model_label(m)))
        .collect()
}

pub fn settings_for(
    lanes: &[(String, String)],
    models: &[MagpieModelInfo],
    chosen: &[String],
) -> (Vec<Value>, Vec<String>, Vec<String>) {
    let effort_opts: Vec<Value> = EFFORT_VALUES
        .iter()
        .map(|(v, lb)| json!({"value": v, "label": lb}))
        .collect();

    let mut default_effort_opts = vec![json!({"value": "default", "label": "跟随溟月自己的配置"})];
    default_effort_opts.extend(effort_opts.clone());

    let mut out = vec![json!({
        "key": "default-effort",
        "label": "所有 agent · 思考强度",
        "hint": "下面某个 agent 选「跟随默认」时用这个（看板里给它单独设过的，先用看板的）",
        "type": "choice",
        "options": default_effort_opts,
        "default": "default",
        "path": "defaults.effort"
    })];

    let opts = model_options(models, chosen, MAX_OPTIONS - 1);
    let mut model_menu = vec![json!({"value": "default", "label": "同主模型"})];
    for (v, lb) in opts {
        model_menu.push(json!({"value": v, "label": lb}));
    }

    let per_lane = if model_menu.len() >= 2 { 2 } else { 1 };
    let room = (MAX_SETTINGS - out.len()) / per_lane;
    let mut included = Vec::new();
    let mut dropped = Vec::new();
    let mut used: HashSet<String> = HashSet::from(["default-effort".to_string()]);

    let mut lane_effort_opts = vec![json!({"value": "default", "label": "跟随默认"})];
    lane_effort_opts.extend(effort_opts);

    for (lid, name) in lanes {
        let s = magpie_slug(lid);
        let m_key = format!("{s}-model");
        let e_key = format!("{s}-effort");
        if included.len() >= room || used.contains(&m_key) {
            dropped.push(lid.clone());
            continue;
        }
        used.insert(m_key.clone());
        used.insert(e_key.clone());
        let label = if name.trim().is_empty() {
            lid.as_str()
        } else {
            name.trim()
        };
        if per_lane == 2 {
            out.push(json!({
                "key": m_key,
                "label": format!("{label} · 模型"),
                "type": "choice",
                "options": model_menu,
                "default": "default",
                "path": format!("lanes.{s}.model")
            }));
        }
        out.push(json!({
            "key": e_key,
            "label": format!("{label} · 思考强度"),
            "type": "choice",
            "options": lane_effort_opts,
            "default": "default",
            "path": format!("lanes.{s}.effort")
        }));
        included.push(lid.clone());
    }

    (out, included, dropped)
}

pub fn check_settings(settings: &[Value]) -> Option<String> {
    if settings.len() > MAX_SETTINGS {
        return Some(format!(
            "{} 条设置，magpie 最多 {MAX_SETTINGS}",
            settings.len()
        ));
    }
    let mut keys = HashSet::new();
    let mut paths = vec!["llm.model".to_string()];
    for s in settings {
        let k = s.get("key").and_then(Value::as_str).unwrap_or("");
        let p = s
            .get("path")
            .and_then(Value::as_str)
            .filter(|x| !x.is_empty())
            .unwrap_or(k);
        if !key_ok_re().is_match(k)
            || matches!(k, "model" | "provider" | "effort" | "subagent")
            || keys.contains(k)
        {
            return Some(format!("key {k:?} 不行"));
        }
        if s.get("label")
            .and_then(Value::as_str)
            .map_or(true, |l| l.trim().is_empty())
        {
            return Some(format!("{k} 没有 label"));
        }
        for o in &paths {
            if p == o
                || p.starts_with(&format!("{o}."))
                || o.starts_with(&format!("{p}."))
            {
                return Some(format!("{k} 的 path {p:?} 和 {o:?} 撞了"));
            }
        }
        if s.get("type").and_then(Value::as_str) != Some("choice") {
            return Some(format!("{k} 不是 choice"));
        }
        let Some(opts) = s.get("options").and_then(Value::as_array) else {
            return Some(format!("{k} 缺少 options"));
        };
        if !(2..=MAX_OPTIONS).contains(&opts.len()) {
            return Some(format!("{k} 的选项不合规（{} 个）", opts.len()));
        }
        let mut val_set = HashSet::new();
        for o in opts {
            let v = o.get("value").and_then(Value::as_str).unwrap_or("");
            if v.is_empty() || v.contains('\n') || v.contains('\r') || !val_set.insert(v) {
                return Some(format!("{k} 的选项值不合规"));
            }
        }
        let def = s.get("default").and_then(Value::as_str).unwrap_or("");
        if !val_set.contains(def) {
            return Some(format!("{k} 的默认值不在选项里"));
        }
        keys.insert(k.to_string());
        paths.push(p.to_string());
    }
    None
}

pub fn render_settings_js(settings: &[Value]) -> String {
    let body = serde_json::to_string_pretty(settings).unwrap_or_else(|_| "[]".to_string());
    format!(
        "// 由 mingyue 生成，别手改：编制或 magpie 的模型目录一变就重写，\n\
         // 然后让 magpie 重新载入插件。每个 agent 两条：模型、思考强度；值在 ~/.config/mingyue/magpie.json 的 lanes 下。\n\
         export const SETTINGS = {body}\n"
    )
}

/// Synchronize Magpie plugin settings (`settings.gen.js` + `magpie plugin add` with `CREATE_NO_WINDOW`).
/// Only writes to `repo_root/magpie-agent-mingyue/settings.gen.js` when Magpie actually has the plugin installed
/// (`in_use == true`) or `MINGYUE_MAGPIE_SETTINGS_JS` is explicitly set.
pub fn sync_magpie_settings(
    repo_root: &Path,
    lanes: &[(String, String)],
    models: &[MagpieModelInfo],
    chosen: &[String],
) -> Value {
    let explicit_file = std::env::var_os("MINGYUE_MAGPIE_SETTINGS_JS")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    sync_magpie_settings_with_target(repo_root, lanes, models, chosen, explicit_file)
}

/// Same as [`sync_magpie_settings`] but with the explicit target already resolved
/// (test hook: avoids mutating process-wide env).
pub(crate) fn sync_magpie_settings_with_target(
    repo_root: &Path,
    lanes: &[(String, String)],
    models: &[MagpieModelInfo],
    chosen: &[String],
    explicit_file: Option<PathBuf>,
) -> Value {
    let (settings, included, dropped) = settings_for(lanes, models, chosen);
    if let Some(bad) = check_settings(&settings) {
        return json!({
            "written": false,
            "reloaded": false,
            "failed": format!("生成的设置不合 magpie 的规矩：{bad}"),
            "included": included,
            "dropped": dropped,
            "settings": settings.len()
        });
    }

    let plugin_dir = repo_root.join("magpie-agent-mingyue");
    let active = in_use(&plugin_dir);

    if !active && explicit_file.is_none() {
        tracing::debug!(
            active,
            has_explicit_file = explicit_file.is_some(),
            settings = settings.len(),
            "magpie settings write skipped"
        );
        return json!({
            "written": false,
            "reloaded": false,
            "failed": null,
            "included": included,
            "dropped": dropped,
            "settings": settings.len()
        });
    }

    let target_file = explicit_file.unwrap_or_else(|| plugin_dir.join("settings.gen.js"));
    let js = render_settings_js(&settings);

    let written = {
        let _guard = sync_lock().lock();
        let old = fs::read_to_string(&target_file).ok();
        if old.as_deref() == Some(js.as_str()) {
            false
        } else if let Err(e) = atomic_write_str(&target_file, &js) {
            return json!({
                "written": false,
                "reloaded": false,
                "failed": format!("写 {} 失败：{e}", target_file.display()),
                "included": included,
                "dropped": dropped,
                "settings": settings.len()
            });
        } else {
            true
        }
    };

    if !active || !written {
        return json!({
            "written": written,
            "reloaded": false,
            "failed": null,
            "included": included,
            "dropped": dropped,
            "settings": settings.len()
        });
    }

    let Some(exe) = magpie_bin() else {
        return json!({
            "written": written,
            "reloaded": false,
            "failed": "找不到 magpie 命令，设置要等下次 magpie 载入插件才更新",
            "included": included,
            "dropped": dropped,
            "settings": settings.len()
        });
    };

    let mut cmd = Command::new(exe);
    cmd.arg("plugin").arg("add").arg(&plugin_dir);
    configure_no_window_std(&mut cmd);

    match cmd.output() {
        Ok(out) if out.status.success() => json!({
            "written": written,
            "reloaded": true,
            "failed": null,
            "included": included,
            "dropped": dropped,
            "settings": settings.len()
        }),
        Ok(out) => {
            let raw = if !out.stderr.is_empty() {
                &out.stderr
            } else {
                &out.stdout
            };
            let txt = String::from_utf8_lossy(raw);
            let tail: String = txt
                .lines()
                .last()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect();
            json!({
                "written": written,
                "reloaded": false,
                "failed": format!("magpie plugin add 失败：{tail}"),
                "included": included,
                "dropped": dropped,
                "settings": settings.len()
            })
        }
        Err(e) => json!({
            "written": written,
            "reloaded": false,
            "failed": format!("magpie plugin add 失败：{e}"),
            "included": included,
            "dropped": dropped,
            "settings": settings.len()
        }),
    }
}

#[cfg(test)]
mod write_failure_tests {
    use crate::config::MagpieModelInfo;
    use std::fs;
    use std::path::PathBuf;

    /// A temp root whose `magpie-agent-mingyue/settings.gen.js` is a directory,
    /// so `atomic_write_str` cannot replace it with a file.
    fn blocked_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "mingyue-magpie-write-fail-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let target = root.join("magpie-agent-mingyue").join("settings.gen.js");
        fs::create_dir_all(&target).expect("create blocked target dir");
        root
    }

    fn sample_models() -> Vec<MagpieModelInfo> {
        serde_json::from_value(serde_json::json!([{ "id": "gpt-test", "name": "gpt-test" }]))
            .expect("valid model info")
    }

    #[test]
    fn unwritable_target_reports_not_written_and_path() {
        let root = blocked_root("explicit");
        let target = root.join("magpie-agent-mingyue").join("settings.gen.js");
        // Point the sync at our blocked target without touching process env.
        let lanes = vec![("lead".to_string(), "lead".to_string())];
        let out = super::sync_magpie_settings_with_target(
            &root,
            &lanes,
            &sample_models(),
            &[],
            Some(target.clone()),
        );
        let _ = fs::remove_dir_all(&root);

        assert_eq!(out.get("written").and_then(serde_json::Value::as_bool), Some(false));
        let failed = out
            .get("failed")
            .and_then(serde_json::Value::as_str)
            .expect("failed must be a string");
        assert!(
            failed.contains(&target.display().to_string()),
            "failed {failed:?} should name {}",
            target.display()
        );
    }
}
