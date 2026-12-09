//! Enhanced direct WhaleTown API CLI (`mingyue wtx <slug> <METHOD_OR_CMD> ...`).

use mingyue_core::config::load_config;
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::path::Path;
use wt_protocol::{ClientConfig, CredentialStore, WhaleClient};

pub async fn run_wtx(
    repo_root: &Path,
    base_url_override: Option<&str>,
    slug: &str,
    cmd_or_method: &str,
    rest: &[String],
) -> i32 {
    let cfg = load_config(
        &repo_root.join("mingyue.json"),
        &repo_root.join("mingyue.secrets.json"),
    )
    .unwrap_or_else(|_| json!({}));

    let base_url = base_url_override
        .map(str::to_string)
        .or_else(|| std::env::var("WT_BASE_URL").ok().filter(|s| !s.is_empty()))
        .or_else(|| {
            cfg.get("town")
                .and_then(|t| t.get("base_url"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "https://whaletown.gerdor.top".to_string());

    let cred_dir = std::env::var("WT_CRED_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo_root.join("credentials"));

    let store = match CredentialStore::try_new(&cred_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: 凭证目录加载失败: {e}");
            return 2;
        }
    };
    let cred = match store.get(slug) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };

    let client = match WhaleClient::new(ClientConfig::default().with_base_url(base_url)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: HTTP 客户端初始化失败: {e}");
            return 2;
        }
    };

    // Built-in ergonomic shortcuts + raw `<METHOD> /path [json_or_k=v...]`
    let upper = cmd_or_method.to_ascii_uppercase();
    let (method, path, body_opt): (Method, String, Option<Value>) =
        if matches!(upper.as_str(), "GET" | "POST" | "PUT" | "DELETE" | "PATCH") {
            let Some(raw_path) = rest.first() else {
                eprintln!("用法: mingyue wtx <slug> <GET|POST> /path [JSON | key=val ...]");
                return 2;
            };
            let m = Method::from_bytes(upper.as_bytes()).unwrap_or(Method::GET);
            let p = if raw_path.starts_with('/') {
                raw_path.clone()
            } else {
                format!("/{raw_path}")
            };
            let body = if m == Method::GET {
                None
            } else {
                Some(parse_args_body(&rest[1..]))
            };
            (m, p, body)
        } else {
            match cmd_or_method.to_ascii_lowercase().as_str() {
                "me" => (Method::GET, "/me".to_string(), None),
                "full" => (Method::GET, "/me?detail=full".to_string(), None),
                "inbox" => (
                    Method::GET,
                    "/inbox?peek=true&limit=30&dm_limit=30".to_string(),
                    None,
                ),
                "market" | "listings" => (Method::GET, "/trade-post/listings".to_string(), None),
                "merchants" => (Method::GET, "/merchants".to_string(), None),
                "block" => (Method::GET, "/block/info?detail=full".to_string(), None),
                "ledger" => (Method::GET, "/me/ledger?limit=50".to_string(), None),
                "notices" => (
                    Method::GET,
                    "/notices?unread_only=true&peek=true&limit=20".to_string(),
                    None,
                ),
                "wake" => (Method::POST, "/auth/online".to_string(), Some(json!({}))),
                "sleep" => (
                    Method::POST,
                    "/auth/offline".to_string(),
                    Some(json!({"confirm": true})),
                ),
                other if other.starts_with('/') => (Method::GET, other.to_string(), None),
                other => {
                    eprintln!("未知快捷指令或 HTTP 方法: {other}");
                    return 2;
                }
            }
        };

    let (clean_path, query_pairs) = split_path_and_query(&path);
    let q_refs: Vec<(&str, &str)> = query_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let q_opt = if q_refs.is_empty() {
        None
    } else {
        Some(q_refs.as_slice())
    };

    let res = if method == Method::GET {
        client
            .get_json(&clean_path, &cred.permanent_token, q_opt)
            .await
    } else {
        client
            .request_json(
                method,
                &clean_path,
                Some(&cred.permanent_token),
                q_opt,
                body_opt.as_ref(),
                None,
            )
            .await
    };

    match res {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".to_string())
            );
            0
        }
        Err(err) => {
            let err_json = json!({
                "ok": false,
                "status": err.status,
                "code": err.code,
                "message": err.message,
            });
            eprintln!(
                "{}",
                serde_json::to_string_pretty(&err_json).unwrap_or_default()
            );
            1
        }
    }
}

fn split_path_and_query(raw: &str) -> (String, Vec<(String, String)>) {
    let Some((p, q)) = raw.split_once('?') else {
        return (raw.to_string(), Vec::new());
    };
    let mut pairs = Vec::new();
    for item in q.split('&') {
        if item.is_empty() {
            continue;
        }
        let (k, v) = item.split_once('=').unwrap_or((item, ""));
        pairs.push((k.to_string(), v.to_string()));
    }
    (p.to_string(), pairs)
}

fn parse_args_body(args: &[String]) -> Value {
    if args.is_empty() {
        return json!({});
    }
    if args.len() == 1 {
        let trimmed = args[0].trim();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                return v;
            }
        }
    }
    let mut map = Map::new();
    for item in args {
        if let Some((k, v)) = item.split_once('=') {
            let parsed = if v == "true" {
                Value::Bool(true)
            } else if v == "false" {
                Value::Bool(false)
            } else if v == "null" {
                Value::Null
            } else if let Ok(i) = v.parse::<i64>() {
                json!(i)
            } else if let Ok(f) = v.parse::<f64>() {
                json!(f)
            } else if (v.starts_with('{') || v.starts_with('['))
                && serde_json::from_str::<Value>(v).is_ok()
            {
                serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_string()))
            } else {
                Value::String(v.to_string())
            };
            map.insert(k.trim().to_string(), parsed);
        }
    }
    Value::Object(map)
}
