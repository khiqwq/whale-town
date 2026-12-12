//! High-performance Axum HTTP/1.1 + SSE + MCP Server (`MingyueServer`) — 100% compatible with `server.py`:
//! - DNS-rebinding `Host` guard (`127.0.0.1`, `localhost`, `::1`, `*.ts.net`, `extra_hosts`);
//! - Tailscale viewer auth (`Tailscale-User-Login`, RFC 2047 `Tailscale-User-Name`, lazy `tailscale status --json` with `CREATE_NO_WINDOW`);
//! - Security headers + `X-Mingyue-Api: 2` + `blake2b` 8-byte weak ETag (`304` with empty body) + `>=1024B` `flate2` gzip;
//! - Event-driven zero-polling SSE `/team/stream` (`retry: 3000`, `hello`, replay, live bus, 1s-coalesced `dirty`, 25s `: ping`);
//! - Disk-first + compile-time embedded static Dashboard asset serving (24 files).

use axum::body::{to_bytes, Body};
use axum::extract::{ConnectInfo, State};
use axum::http::header::{
    ACCEPT_ENCODING, ALLOW, AUTHORIZATION, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH,
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HOST, IF_NONE_MATCH, ORIGIN, REFERRER_POLICY,
    RETRY_AFTER, VARY, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use base64::Engine as _;
use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use futures::stream;
use mingyue_core::util::{configure_no_window_std, now_sec, weak_etag, which_bin, DirtyVersions};
use mingyue_core::mcp::McpHttpOutcome;
use mingyue_core::MingyueApp;
use parking_lot::{Mutex, RwLock};
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot};
use tokio::time::Instant;

include!(concat!(env!("OUT_DIR"), "/embedded_dashboard.rs"));

/// Number of static dashboard files embedded at compile time.
pub fn embedded_asset_count() -> usize {
    EMBEDDED_DASHBOARD.len()
}

const LOOPBACK_HOSTS: &[&str] = &["127.0.0.1", "localhost", "::1"];
const PROXY_HEADERS: &[&str] = &[
    "tailscale-user-login",
    "x-forwarded-for",
    "x-forwarded-host",
    "forwarded",
];
const ALLOWED_SPECTATOR_Q: &[&str] = &[
    "town_id",
    "limit",
    "source",
    "category",
    "item_code",
    "quality_tier",
    "interval",
];

fn spectator_ttl(path: &str) -> Option<f64> {
    match path {
        "/api/spectator/overview" => Some(10.0),
        "/api/spectator/leaderboards" => Some(30.0),
        "/api/spectator/events" => Some(10.0),
        "/api/spectator/newspaper" => Some(60.0),
        "/api/spectator/forum" => Some(30.0),
        "/api/spectator/towns" => Some(60.0),
        "/api/spectator/market/summary" => Some(20.0),
        "/api/spectator/market/kline" => Some(20.0),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    /// Target port (`0` binds an ephemeral port; `> 0` tries `port..port+12` if `allow_port_fallback` is true).
    pub port: u16,
    pub allow_port_fallback: bool,
    pub static_dir: Option<PathBuf>,
    pub admins: Option<Vec<String>>,
    pub extra_hosts: Vec<String>,
    pub gzip_enabled: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8787,
            allow_port_fallback: true,
            static_dir: None,
            admins: None,
            extra_hosts: Vec::new(),
            gzip_enabled: true,
        }
    }
}

struct CachedSpectatorEntry {
    fetched_at: f64,
    body: Bytes,
    etag: String,
}

struct SpectatorCache {
    http: Client,
    entries: Mutex<HashMap<String, CachedSpectatorEntry>>,
}

impl SpectatorCache {
    fn new() -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .user_agent("mingyue-dashboard/2.0")
            .gzip(true)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Cache entries are scoped by upstream host: hot-reloading `town_url` must never
    /// serve spectator data fetched from the previously configured server.
    fn cache_key(upstream: &str, path: &str, query: &str) -> String {
        format!("{upstream}\u{1f}{path}?{query}")
    }

    async fn fetch(
        &self,
        upstream: &str,
        path: &str,
        query: &str,
        ttl: f64,
    ) -> (u16, Bytes, Option<String>) {
        let key = Self::cache_key(upstream, path, query);
        let now = now_sec();
        {
            let g = self.entries.lock();
            if let Some(hit) = g.get(&key) {
                if now - hit.fetched_at < ttl {
                    return (200, hit.body.clone(), Some(hit.etag.clone()));
                }
            }
        }

        let url = if query.is_empty() {
            format!("{upstream}{path}")
        } else {
            format!("{upstream}{path}?{query}")
        };

        let mut last_err = String::new();
        for attempt in 0..2 {
            match self
                .http
                .get(&url)
                .header("Accept", "application/json")
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let body = resp.bytes().await.unwrap_or_default();
                    if status == 200 {
                        let tag = weak_etag(&body, b"");
                        let mut g = self.entries.lock();
                        if g.len() > 64 {
                            if let Some(oldest_key) = g
                                .iter()
                                .min_by(|a, b| {
                                    a.1.fetched_at
                                        .partial_cmp(&b.1.fetched_at)
                                        .unwrap_or(std::cmp::Ordering::Equal)
                                })
                                .map(|(k, _)| k.clone())
                            {
                                g.remove(&oldest_key);
                            }
                        }
                        g.insert(
                            key,
                            CachedSpectatorEntry {
                                fetched_at: now_sec(),
                                body: body.clone(),
                                etag: tag.clone(),
                            },
                        );
                        return (200, body, Some(tag));
                    }
                    return (status, body, None);
                }
                Err(e) => {
                    last_err = e.to_string();
                    if attempt == 0 {
                        tokio::time::sleep(Duration::from_millis(350)).await;
                    }
                }
            }
        }

        // Fallback to stale cache if upstream is unreachable
        if let Some(stale) = self.entries.lock().get(&key) {
            return (200, stale.body.clone(), Some(stale.etag.clone()));
        }

        let err_bytes = Bytes::from(
            serde_json::to_vec(&json!({
                "error": "UPSTREAM_UNREACHABLE",
                "detail": last_err,
            }))
            .unwrap_or_default(),
        );
        (502, err_bytes, None)
    }
}

struct ServerShared {
    app: Arc<MingyueApp>,
    static_dir: Option<PathBuf>,
    spectator_cache: SpectatorCache,
    admins_cfg: Option<Vec<String>>,
    resolved_admins: RwLock<Option<HashSet<String>>>,
    extra_hosts: HashSet<String>,
    gzip_enabled: bool,
    embedded_map: HashMap<&'static str, &'static EmbeddedAsset>,
}

impl ServerShared {
    fn dynamic_extra_hosts(&self) -> HashSet<String> {
        let mut out = self.extra_hosts.clone();
        if let Some(arr) = self
            .app
            .ctx
            .cfg
            .read()
            .get("dashboard")
            .and_then(|d| d.get("extra_hosts"))
            .and_then(Value::as_array)
        {
            for v in arr {
                if let Some(s) = v.as_str() {
                    let h = s.trim().to_ascii_lowercase();
                    if !h.is_empty() {
                        out.insert(h);
                    }
                }
            }
        }
        out
    }

    fn admins(&self) -> HashSet<String> {
        if let Some(arr) = self
            .app
            .ctx
            .cfg
            .read()
            .get("dashboard")
            .and_then(|d| d.get("admins"))
            .and_then(Value::as_array)
        {
            let dyn_set: HashSet<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            if !dyn_set.is_empty() {
                return dyn_set;
            }
        }
        if let Some(ref set) = *self.resolved_admins.read() {
            return set.clone();
        }
        let raw_list = match &self.admins_cfg {
            Some(v) => v.clone(),
            None => tailnet_owner().into_iter().collect(),
        };
        let set: HashSet<String> = raw_list
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        *self.resolved_admins.write() = Some(set.clone());
        set
    }

    fn host_ok(&self, headers: &HeaderMap) -> bool {
        let Some(raw) = headers.get(HOST).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let h = extract_hostname(raw);
        LOOPBACK_HOSTS.contains(&h.as_str())
            || h.parse::<std::net::IpAddr>().is_ok()
            || h.ends_with(".ts.net")
            || self.dynamic_extra_hosts().contains(&h)
    }

    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        let Some(orig) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
            return true;
        };
        let Ok(uri) = orig.parse::<Uri>() else {
            return false;
        };
        let Some(host) = uri.host() else {
            return false;
        };
        let h = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        LOOPBACK_HOSTS.contains(&h.as_str())
            || h.parse::<std::net::IpAddr>().is_ok()
            || h.ends_with(".ts.net")
            || self.dynamic_extra_hosts().contains(&h)
    }

    fn viewer(&self, headers: &HeaderMap) -> Value {
        let host_str = headers
            .get(HOST)
            .and_then(|v| v.to_str().ok())
            .map(extract_hostname)
            .unwrap_or_default();
        let proxied = PROXY_HEADERS.iter().any(|k| headers.contains_key(*k))
            || !LOOPBACK_HOSTS.contains(&host_str.as_str());
        if !proxied {
            return json!({
                "can_control": true,
                "who": "本机",
                "via": "local",
            });
        }

        let login = headers
            .get("tailscale-user-login")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string();
        let raw_name = headers
            .get("tailscale-user-name")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim();
        let name = decode_rfc2047(raw_name);
        let ok = !login.is_empty() && self.admins().contains(&login.to_ascii_lowercase());
        let who = if !name.is_empty() {
            name
        } else if !login.is_empty() {
            login.clone()
        } else {
            "内网访客".to_string()
        };
        json!({
            "can_control": ok,
            "who": who,
            "login": if login.is_empty() { Value::Null } else { Value::String(login) },
            "via": "tailnet",
        })
    }
}

pub struct MingyueServer {
    addr: SocketAddr,
    url: String,
    mcp_url: String,
    app: Arc<MingyueApp>,
    shutdown_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    join_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl MingyueServer {
    pub async fn start(app: Arc<MingyueApp>, cfg: ServerConfig) -> Result<Self, String> {
        let listener = bind_with_fallback(&cfg.host, cfg.port, cfg.allow_port_fallback).await?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("local_addr failed: {e}"))?;
        let actual_port = addr.port();
        let disp_host = if cfg.host == "0.0.0.0" || cfg.host == "::" {
            "127.0.0.1"
        } else {
            &cfg.host
        };
        let url = format!("http://{disp_host}:{actual_port}/");
        let mcp_url = format!("http://{disp_host}:{actual_port}/mcp");
        app.update_advertised_mcp_url(mcp_url.clone());

        let static_dir = cfg.static_dir.and_then(|p| {
            if p.is_dir() {
                Some(p.canonicalize().unwrap_or(p))
            } else {
                None
            }
        });

        let mut embedded_map = HashMap::with_capacity(EMBEDDED_DASHBOARD.len());
        for asset in EMBEDDED_DASHBOARD {
            embedded_map.insert(asset.path, asset);
        }

        let extra_hosts: HashSet<String> = cfg
            .extra_hosts
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();

        let shared = Arc::new(ServerShared {
            app: app.clone(),
            static_dir,
            spectator_cache: SpectatorCache::new(),
            admins_cfg: cfg.admins,
            resolved_admins: RwLock::new(None),
            extra_hosts,
            gzip_enabled: cfg.gzip_enabled,
            embedded_map,
        });

        let router = Router::new()
            .route("/", any(dispatch_request))
            .route("/{*path}", any(dispatch_request))
            .with_state(shared);

        let (tx, rx) = oneshot::channel::<()>();
        let shutdown_tx = Arc::new(Mutex::new(Some(tx)));
        {
            let stx_for_cb = shutdown_tx.clone();
            let app_weak = Arc::downgrade(&app);
            app.set_server_shutdown_cb(Arc::new(move || {
                if let Some(t) = stx_for_cb.lock().take() {
                    let _ = t.send(());
                }
                if let Some(a) = app_weak.upgrade() {
                    a.shutdown();
                }
            }));
        }

        let make_svc = router.into_make_service_with_connect_info::<SocketAddr>();
        let jh = tokio::spawn(async move {
            let _ = axum::serve(listener, make_svc)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
        });

        Ok(Self {
            addr,
            url,
            mcp_url,
            app,
            shutdown_tx,
            join_handle: Mutex::new(Some(jh)),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn mcp_url(&self) -> &str {
        &self.mcp_url
    }

    pub fn app(&self) -> &Arc<MingyueApp> {
        &self.app
    }

    pub async fn wait_until_stopped(&self) {
        let jh = self.join_handle.lock().take();
        if let Some(h) = jh {
            let _ = h.await;
        }
    }

    pub async fn shutdown(&self) {
        let tx = self.shutdown_tx.lock().take();
        if let Some(t) = tx {
            let _ = t.send(());
        }
        let jh = self.join_handle.lock().take();
        if let Some(h) = jh {
            let _ = h.await;
        }
        self.app.shutdown();
    }
}

async fn bind_with_fallback(host: &str, port: u16, fallback: bool) -> Result<TcpListener, String> {
    if port == 0 || !fallback {
        return TcpListener::bind((host, port))
            .await
            .map_err(|e| format!("无法绑定 {host}:{port}: {e}"));
    }
    let mut last_err = String::new();
    for p in port..port.saturating_add(12) {
        match TcpListener::bind((host, p)).await {
            Ok(l) => return Ok(l),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!(
        "端口 {port}~{} 均被占用：{last_err}",
        port.saturating_add(11)
    ))
}

// ============================================================================
// Unified Request Dispatcher (`GET`, `HEAD`, `POST`, `DELETE`)
// ============================================================================

async fn dispatch_request(
    State(srv): State<Arc<ServerShared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request<Body>,
) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = uri.path().to_string();
    let raw_query = uri.query().unwrap_or("").to_string();
    let headers = req.headers().clone();

    match method {
        Method::GET | Method::HEAD => {
            handle_get_or_head(&srv, &method, &path, &raw_query, &headers).await
        }
        Method::POST => {
            let body_bytes = match to_bytes(req.into_body(), 4 * 1024 * 1024).await {
                Ok(b) => b,
                Err(_) => {
                    return send_json(
                        &srv,
                        &Method::POST,
                        &path,
                        &headers,
                        413,
                        &json!({"error": "payload too large"}),
                    );
                }
            };
            handle_post(&srv, peer, &path, &raw_query, &headers, &body_bytes).await
        }
        Method::DELETE => handle_delete(&srv, peer, &path, &headers).await,
        _ => send_json(
            &srv,
            &method,
            &path,
            &headers,
            405,
            &json!({"error": "method not allowed"}),
        ),
    }
}

async fn handle_get_or_head(
    srv: &Arc<ServerShared>,
    method: &Method,
    path: &str,
    raw_query: &str,
    headers: &HeaderMap,
) -> Response {
    if !srv.host_ok(headers) {
        return send_json(
            srv,
            method,
            path,
            headers,
            403,
            &json!({"error": "unknown host"}),
        );
    }

    if path == "/mcp" {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        let hm = resp.headers_mut();
        hm.insert(ALLOW, HeaderValue::from_static("POST, DELETE"));
        hm.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
        apply_security_headers(hm, path);
        return resp;
    }

    let qmap = parse_query_map(raw_query);

    // 1. Spectator endpoints (TTL cached + demo MockWorld direct fast-path)
    if let Some(ttl) = spectator_ttl(path) {
        if let Some(ref mw) = srv.app.mock_world {
            let sub = path.trim_start_matches("/api/spectator/");
            if let Some(val) = mw.spectator_response(sub) {
                let raw = Bytes::from(serde_json::to_vec(&val).unwrap_or_default());
                let tag = weak_etag(&raw, b"");
                return send_bytes(
                    srv,
                    method,
                    path,
                    headers,
                    200,
                    raw,
                    "application/json; charset=utf-8",
                    "no-store",
                    Some(&tag),
                );
            }
        }
        let filtered_q = filter_spectator_query(&qmap);
        let upstream = srv.app.ctx.town_url_str();
        let (st, body, tag) = srv
            .spectator_cache
            .fetch(&upstream, path, &filtered_q, ttl)
            .await;
        return send_bytes(
            srv,
            method,
            path,
            headers,
            st,
            body,
            "application/json; charset=utf-8",
            "no-store",
            tag.as_deref(),
        );
    }

    // 2. Viewer identity & sanitized configuration
    if path == "/team/whoami" {
        let viewer = srv.viewer(headers);
        return send_json(srv, method, path, headers, 200, &viewer);
    }
    if path == "/team/config" {
        let viewer = srv.viewer(headers);
        if viewer.get("can_control").and_then(Value::as_bool) != Some(true) {
            return send_json(
                srv,
                method,
                path,
                headers,
                403,
                &json!({"ok": false, "error": "只读访客无法读取系统配置"}),
            );
        }
        return send_json(srv, method, path, headers, 200, &srv.app.config_get(false));
    }

    // 3. `/team/state` (ignores volatile `now`/`seq`/`sweeps` for weak ETag!)
    if path == "/team/state" {
        let (stable_map, volatile_map) = srv.app.state_parts();
        let viewer = srv.viewer(headers);
        let stable_bytes =
            serde_json::to_vec(&Value::Object(stable_map)).unwrap_or_else(|_| b"{}".to_vec());
        let viewer_bytes = serde_json::to_vec(&viewer).unwrap_or_else(|_| b"{}".to_vec());
        let tag = weak_etag(&stable_bytes, &viewer_bytes);

        if etag_matches(headers, &tag) {
            return send_bytes(
                srv,
                method,
                path,
                headers,
                304,
                Bytes::new(),
                "application/json; charset=utf-8",
                "no-store",
                Some(&tag),
            );
        }

        let mut tail_map = volatile_map;
        tail_map.insert("viewer".to_string(), viewer);
        let tail_bytes =
            serde_json::to_vec(&Value::Object(tail_map)).unwrap_or_else(|_| b"{}".to_vec());

        let mut merged = Vec::with_capacity(stable_bytes.len() + tail_bytes.len() + 2);
        if stable_bytes.len() >= 2 && tail_bytes.len() >= 2 {
            merged.extend_from_slice(&stable_bytes[..stable_bytes.len() - 1]);
            merged.push(b',');
            merged.extend_from_slice(&tail_bytes[1..]);
        } else {
            merged.extend_from_slice(&stable_bytes);
        }

        return send_bytes(
            srv,
            method,
            path,
            headers,
            200,
            Bytes::from(merged),
            "application/json; charset=utf-8",
            "no-store",
            Some(&tag),
        );
    }

    // 4. `/team/assets`, `/team/blocks`, `/team/comms`, `/team/events`
    if path == "/team/assets" {
        return send_versioned_json(srv, method, path, headers, &srv.app.assets(), b"");
    }
    if path == "/team/blocks" {
        return send_versioned_json(srv, method, path, headers, &srv.app.blocks(), b"");
    }
    if path == "/team/comms" {
        let after = qmap
            .get("after")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let scope = after.to_string();
        return send_versioned_json(
            srv,
            method,
            path,
            headers,
            &srv.app.comms(after),
            scope.as_bytes(),
        );
    }
    if path == "/team/events" {
        let after = qmap
            .get("after")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let limit = qmap
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(300);
        let lane = qmap
            .get("lane")
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let slug = qmap
            .get("slug")
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let evs = srv.app.ctx.bus.after(after, limit, lane, slug);
        let seq = srv.app.ctx.bus.seq();
        return send_json(
            srv,
            method,
            path,
            headers,
            200,
            &json!({"events": evs, "seq": seq}),
        );
    }

    // 5. SSE `/team/stream`
    if path == "/team/stream" {
        let q_after = qmap
            .get("after")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let hdr_last = headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let cursor = q_after.max(hdr_last);
        let notify = qmap.get("notify").map(String::as_str) == Some("1");
        return handle_sse_stream(srv.clone(), method, cursor, notify);
    }

    // 6. `/team/inbox/{slug}` & `/team/dm/{slug}/{peer}` (admin only)
    if path.starts_with("/team/inbox/") || path.starts_with("/team/dm/") {
        let viewer = srv.viewer(headers);
        if viewer.get("can_control").and_then(Value::as_bool) != Some(true) {
            return send_json(
                srv,
                method,
                path,
                headers,
                403,
                &json!({"ok": false, "error": "只读访客看不到居民的私聊"}),
            );
        }
        let parts: Vec<String> = path
            .split('/')
            .skip(3)
            .filter(|s| !s.is_empty())
            .map(|s| {
                urlencoding::decode(s)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| s.to_string())
            })
            .collect();
        if path.starts_with("/team/inbox/") && parts.len() == 1 {
            let limit = qmap
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(20);
            let out = srv.app.ctx.inbox.read(&parts[0], limit, 20.0, false).await;
            return send_json(srv, method, path, headers, 200, &out);
        }
        if path.starts_with("/team/dm/") && parts.len() == 2 {
            let limit = qmap
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(30);
            let out = srv
                .app
                .ctx
                .inbox
                .thread(&parts[0], &parts[1], limit, 15.0)
                .await;
            return send_json(srv, method, path, headers, 200, &out);
        }
        return send_json(
            srv,
            method,
            path,
            headers,
            404,
            &json!({"error": "not found"}),
        );
    }

    // 7. `/team/resident/{slug}`
    if let Some(raw_slug) = path.strip_prefix("/team/resident/") {
        let slug = urlencoding::decode(raw_slug)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| raw_slug.to_string());
        let Some(mut detail) = srv.app.resident_detail(&slug) else {
            return send_json(
                srv,
                method,
                path,
                headers,
                404,
                &json!({"error": "not found"}),
            );
        };
        if let Some(obj) = detail.as_object_mut() {
            obj.insert(
                "events".to_string(),
                Value::Array(srv.app.ctx.bus.after(0, 60, None, Some(&slug))),
            );
        }
        return send_versioned_json(srv, method, path, headers, &detail, b"");
    }

    // 8. `/team/receipt/{wo_id}`
    if let Some(raw_wo) = path.strip_prefix("/team/receipt/") {
        let wo_id = urlencoding::decode(raw_wo)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| raw_wo.to_string());
        let doc = srv
            .app
            .receipt(&wo_id)
            .unwrap_or_else(|| json!({"error": "没有回执"}));
        return send_json(srv, method, path, headers, 200, &doc);
    }

    // 9. Static Dashboard files (disk-first + embedded fallback)
    serve_static(srv, method, path, headers)
}

// ============================================================================
// Event-Driven SSE Stream (`/team/stream`) — 0.00% Idle CPU
// ============================================================================

struct SseConnState {
    srv: Arc<ServerShared>,
    bus_rx: broadcast::Receiver<Value>,
    last_vers: DirtyVersions,
    next_dirty_at: Instant,
    last_ping_at: Instant,
    after_seq: u64,
    notify: bool,
}

/// SSE keepalive cadence. 25s is comfortably below common 30-100s proxy idle
/// timeouts while cutting keepalive frames ~40% vs. the old 15s ping.
fn sse_ping_interval() -> Duration {
    static SECS: OnceLock<u64> = OnceLock::new();
    let secs = *SECS.get_or_init(|| {
        std::env::var("MINGYUE_SSE_PING_SEC")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(25)
            .clamp(5, 120)
    });
    Duration::from_secs(secs)
}

fn handle_sse_stream(
    srv: Arc<ServerShared>,
    method: &Method,
    cursor: u64,
    notify: bool,
) -> Response {
    if method == Method::HEAD {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::OK;
        let hm = resp.headers_mut();
        hm.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        hm.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        apply_security_headers(hm, "/team/stream");
        return resp;
    }

    let bus_rx = srv.app.ctx.bus.subscribe();
    let init_vers = srv.app.ctx.dirty.versions();
    let cur_seq = srv.app.ctx.bus.seq();

    // Build initial burst (`retry: 3000`, `event: hello`, and missed event replay)
    let mut initial_buf = String::from("retry: 3000\n\n");
    if notify {
        let hello = json!({"api": 2, "seq": cur_seq});
        initial_buf.push_str("event: hello\ndata: ");
        initial_buf.push_str(&serde_json::to_string(&hello).unwrap_or_else(|_| "{}".to_string()));
        initial_buf.push_str("\n\n");
    }
    let mut max_sent = cursor;
    // Size the replay burst to the actual backlog so a client resuming from a stale
    // cursor drains it in one frame instead of 300-event chunks. Clamped to >=1 since
    // `after()` treats `limit` as "newest N", not "all".
    let replay_limit = usize::try_from(cur_seq.saturating_sub(cursor)).unwrap_or(usize::MAX);
    for ev in srv.app.ctx.bus.after(cursor, replay_limit, None, None) {
        let seq = ev.get("seq").and_then(Value::as_u64).unwrap_or(0);
        if seq > max_sent {
            max_sent = seq;
        }
        if let Ok(line) = serde_json::to_string(&ev) {
            initial_buf.push_str(&format!("id: {seq}\ndata: {line}\n\n"));
        }
    }

    let now_inst = Instant::now();
    let state = SseConnState {
        srv,
        bus_rx,
        last_vers: init_vers,
        next_dirty_at: now_inst,
        last_ping_at: now_inst,
        after_seq: max_sent,
        notify,
    };

    let head_stream =
        stream::once(
            async move { Ok::<Bytes, std::convert::Infallible>(Bytes::from(initial_buf)) },
        );
    let tail_stream = stream::unfold(state, |mut st| async move {
        loop {
            let now = Instant::now();

            // Check dirty versions if `notify=1` and 1-second throttle window has elapsed
            if st.notify {
                let cur_vers = st.srv.app.ctx.dirty.versions();
                if cur_vers != st.last_vers && now >= st.next_dirty_at {
                    let changed = cur_vers.diff_names(&st.last_vers);
                    st.last_vers = cur_vers;
                    st.next_dirty_at = now + Duration::from_secs(1);
                    if !changed.is_empty() {
                        let payload = json!({"r": changed});
                        let frame = format!(
                            "event: dirty\ndata: {}\n\n",
                            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
                        );
                        st.last_ping_at = now;
                        return Some((
                            Ok::<Bytes, std::convert::Infallible>(Bytes::from(frame)),
                            st,
                        ));
                    }
                }
            }

            // Keepalive comment `: ping\n\n` (default 25s, env-tunable).
            if now.duration_since(st.last_ping_at) >= sse_ping_interval() {
                st.last_ping_at = now;
                return Some((
                    Ok::<Bytes, std::convert::Infallible>(Bytes::from_static(b": ping\n\n")),
                    st,
                ));
            }

            let ping_rem = sse_ping_interval()
                .checked_sub(now.duration_since(st.last_ping_at))
                .unwrap_or(Duration::from_millis(50));

            let has_pending_throttled_dirty =
                st.notify && st.srv.app.ctx.dirty.versions() != st.last_vers;

            if has_pending_throttled_dirty {
                let throttle_rem = st
                    .next_dirty_at
                    .checked_duration_since(now)
                    .unwrap_or(Duration::from_millis(10));
                let wait_dur = ping_rem.min(throttle_rem);
                tokio::select! {
                    recv_res = st.bus_rx.recv() => {
                        if let Some(frame) = handle_bus_recv(recv_res, &mut st) {
                            return Some((Ok(frame), st));
                        }
                    }
                    _ = tokio::time::sleep(wait_dur) => {}
                }
            } else if st.notify {
                // Clone the `Arc` so `dirty_notified` does not borrow `st`; otherwise the
                // mutable `&mut st` uses inside `select!` conflict with the pinned future.
                let dirty = st.srv.app.ctx.dirty.clone();
                let dirty_notified = dirty.notified();
                tokio::pin!(dirty_notified);
                // `Notified` only joins the waiter list once polled or explicitly enabled.
                // Arm it BEFORE re-verifying versions, otherwise a bump landing between the
                // version check and the `select!` would be lost until the keepalive ping.
                let _ = dirty_notified.as_mut().enable();
                if dirty.versions() != st.last_vers {
                    continue;
                }
                tokio::select! {
                    recv_res = st.bus_rx.recv() => {
                        if let Some(frame) = handle_bus_recv(recv_res, &mut st) {
                            return Some((Ok(frame), st));
                        }
                    }
                    _ = &mut dirty_notified => {}
                    _ = tokio::time::sleep(ping_rem) => {}
                }
            } else {
                tokio::select! {
                    recv_res = st.bus_rx.recv() => {
                        if let Some(frame) = handle_bus_recv(recv_res, &mut st) {
                            return Some((Ok(frame), st));
                        }
                    }
                    _ = tokio::time::sleep(ping_rem) => {}
                }
            }
        }
    });

    let combined = futures::StreamExt::chain(head_stream, tail_stream);
    let mut resp = Response::new(Body::from_stream(combined));
    *resp.status_mut() = StatusCode::OK;
    let hm = resp.headers_mut();
    hm.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    hm.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    hm.insert("connection", HeaderValue::from_static("keep-alive"));
    apply_security_headers(hm, "/team/stream");
    resp
}

fn handle_bus_recv(
    res: Result<Value, broadcast::error::RecvError>,
    st: &mut SseConnState,
) -> Option<Bytes> {
    match res {
        Ok(ev) => {
            let seq = ev.get("seq").and_then(Value::as_u64).unwrap_or(0);
            if seq > st.after_seq {
                st.after_seq = seq;
                st.last_ping_at = Instant::now();
                let line = serde_json::to_string(&ev).ok()?;
                Some(Bytes::from(format!("id: {seq}\ndata: {line}\n\n")))
            } else {
                None
            }
        }
        Err(broadcast::error::RecvError::Lagged(_)) => {
            let missed = st.srv.app.ctx.bus.after(st.after_seq, 200, None, None);
            let mut buf = String::new();
            for ev in missed {
                let seq = ev.get("seq").and_then(Value::as_u64).unwrap_or(0);
                if seq > st.after_seq {
                    st.after_seq = seq;
                    if let Ok(line) = serde_json::to_string(&ev) {
                        buf.push_str(&format!("id: {seq}\ndata: {line}\n\n"));
                    }
                }
            }
            if buf.is_empty() {
                None
            } else {
                st.last_ping_at = Instant::now();
                Some(Bytes::from(buf))
            }
        }
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

// ============================================================================
// POST & DELETE (`/team/control`, `/mcp`)
// ============================================================================

/// Upper bound on one `/mcp` JSON-RPC dispatch (tool calls may wait on upstream I/O).
const MCP_HANDLER_TIMEOUT: Duration = Duration::from_secs(120);
/// In-flight `/mcp` request cap; excess requests get `503` + `Retry-After` (backpressure).
const MCP_MAX_INFLIGHT: usize = 32;
/// Process-wide limiter shared by every `/mcp` POST.
fn mcp_backpressure() -> &'static tokio::sync::Semaphore {
    static SEM: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    SEM.get_or_init(|| tokio::sync::Semaphore::new(MCP_MAX_INFLIGHT))
}

fn check_mcp_access(
    srv: &ServerShared,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<(), (u16, String)> {
    if !srv.host_ok(headers) || !peer.ip().is_loopback() {
        return Err((403, "forbidden".to_string()));
    }
    if !srv.origin_ok(headers) {
        return Err((403, "origin not allowed".to_string()));
    }
    let viewer = srv.viewer(headers);
    if viewer.get("can_control").and_then(Value::as_bool) != Some(true) {
        let who = viewer.get("who").and_then(Value::as_str).unwrap_or("访客");
        return Err((403, format!("只读：{who} 不在看板管理员名单里")));
    }
    let auth_hdr = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok());
    if !srv.app.mcp.check_auth(auth_hdr) {
        return Err((
            401,
            "缺少或错误的 token：见 ~/.config/mingyue/mcp.json".to_string(),
        ));
    }
    Ok(())
}

fn build_mcp_response(status: u16, body: Option<Value>, session_id: Option<&str>) -> Response {
    let raw = match body {
        Some(ref v) => Bytes::from(serde_json::to_vec(v).unwrap_or_default()),
        None => Bytes::new(),
    };
    let mut resp = Response::new(Body::from(raw.clone()));
    *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let hm = resp.headers_mut();
    if body.is_some() {
        hm.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
    }
    if let Some(sid) = session_id {
        if let Ok(hv) = HeaderValue::from_str(sid) {
            hm.insert("mcp-session-id", hv);
        }
    }
    if status == 401 {
        hm.insert(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"mingyue\""),
        );
    }
    if let Ok(cl) = HeaderValue::from_str(&raw.len().to_string()) {
        hm.insert(CONTENT_LENGTH, cl);
    }
    hm.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_security_headers(hm, "/mcp");
    resp
}

async fn handle_post(
    srv: &Arc<ServerShared>,
    peer: SocketAddr,
    path: &str,
    raw_query: &str,
    headers: &HeaderMap,
    body_bytes: &Bytes,
) -> Response {
    if path == "/mcp" {
        if let Err((code, msg)) = check_mcp_access(srv, peer, headers) {
            return build_mcp_response(
                code,
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32001, "message": msg }
                })),
                None,
            );
        }

        let payload: Value = match serde_json::from_slice(body_bytes) {
            Ok(v) => v,
            Err(_) => {
                return build_mcp_response(
                    400,
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": "Parse error" }
                    })),
                    None,
                );
            }
        };

        let is_init = match &payload {
            Value::Object(m) => m.get("method").and_then(Value::as_str) == Some("initialize"),
            Value::Array(arr) => arr
                .iter()
                .any(|x| x.get("method").and_then(Value::as_str) == Some("initialize")),
            _ => false,
        };
        let has_tool_call = match &payload {
            Value::Object(m) => m.get("method").and_then(Value::as_str) == Some("tools/call"),
            Value::Array(arr) => arr
                .iter()
                .any(|x| x.get("method").and_then(Value::as_str) == Some("tools/call")),
            _ => false,
        };

        let sid_hdr = if is_init {
            None
        } else {
            headers
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let full_tools = raw_query.split('&').any(|kv| kv == "tools=full");
        let (outcome, overflow) = match mcp_backpressure().try_acquire() {
            Ok(_permit) => {
                let r = tokio::time::timeout(
                    MCP_HANDLER_TIMEOUT,
                    srv.app.mcp.handle_post(payload, sid_hdr, full_tools),
                )
                .await;
                match r {
                    Ok(o) => (o, false),
                    Err(_) => (
                        McpHttpOutcome {
                            status: 504,
                            session_id: sid_hdr.map(str::to_string),
                            body: Some(json!({
                                "jsonrpc": "2.0",
                                "id": null,
                                "error": { "code": -32002, "message": "MCP handler timed out" }
                            })),
                        },
                        false,
                    ),
                }
            }
            Err(_) => (
                McpHttpOutcome {
                    status: 503,
                    session_id: sid_hdr.map(str::to_string),
                    body: Some(json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32003, "message": "MCP server busy, retry later" }
                    })),
                },
                true,
            ),
        };
        if has_tool_call {
            srv.app.ctx.dirty.bump_state();
        }
        let mut resp =
            build_mcp_response(outcome.status, outcome.body, outcome.session_id.as_deref());
        if overflow {
            resp.headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("1"));
        }
        return resp;
    }

    // Dashboard `/team/control`
    let has_x_mingyue = headers.get("x-mingyue").and_then(|v| v.to_str().ok()) == Some("1");
    if !srv.host_ok(headers) || !peer.ip().is_loopback() || !has_x_mingyue {
        return send_json(
            srv,
            &Method::POST,
            path,
            headers,
            403,
            &json!({"error": "forbidden"}),
        );
    }

    let viewer = srv.viewer(headers);
    if viewer.get("can_control").and_then(Value::as_bool) != Some(true) {
        let who = viewer.get("who").and_then(Value::as_str).unwrap_or("访客");
        return send_json(
            srv,
            &Method::POST,
            path,
            headers,
            403,
            &json!({"ok": false, "error": format!("只读：{who} 不在看板管理员名单里，只能看不能操作")}),
        );
    }

    if path != "/team/control" {
        return send_json(
            srv,
            &Method::POST,
            path,
            headers,
            404,
            &json!({"error": "not found"}),
        );
    }

    let body_json: Value = if body_bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body_bytes) {
            Ok(v) => v,
            Err(_) => {
                return send_json(
                    srv,
                    &Method::POST,
                    path,
                    headers,
                    400,
                    &json!({"error": "bad json"}),
                );
            }
        }
    };

    let result = srv.app.control(&body_json).await;
    srv.app.ctx.dirty.bump_all();
    send_json(srv, &Method::POST, path, headers, 200, &result)
}

async fn handle_delete(
    srv: &Arc<ServerShared>,
    peer: SocketAddr,
    path: &str,
    headers: &HeaderMap,
) -> Response {
    if path != "/mcp" {
        return send_json(
            srv,
            &Method::DELETE,
            path,
            headers,
            404,
            &json!({"error": "not found"}),
        );
    }
    if let Err((code, msg)) = check_mcp_access(srv, peer, headers) {
        return build_mcp_response(code, Some(json!({"error": msg})), None);
    }
    let sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok());
    let _ = srv.app.mcp.handle_delete(sid);
    srv.app.ctx.dirty.bump_state();
    build_mcp_response(204, None, None)
}

// ============================================================================
// Dual-Mode Static File Serving (Disk Priority + Embedded Single-Binary Fallback)
// ============================================================================

fn sanitize_rel_path(path: &str) -> Result<String, ()> {
    let trimmed = path.trim_start_matches('/');
    let rel = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };
    if rel.contains('\\') || rel.contains('\0') {
        return Err(());
    }
    let p = Path::new(rel);
    let mut parts = Vec::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or(())?;
                if s.is_empty() {
                    return Err(());
                }
                parts.push(s);
            }
            _ => return Err(()),
        }
    }
    if parts.is_empty() {
        Ok("index.html".to_string())
    } else {
        Ok(parts.join("/"))
    }
}

fn disk_content_type(rel: &str) -> &'static str {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "text/javascript; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".webmanifest") {
        "application/manifest+json; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn serve_static(srv: &ServerShared, method: &Method, path: &str, headers: &HeaderMap) -> Response {
    let Ok(rel) = sanitize_rel_path(path) else {
        return send_json(
            srv,
            method,
            path,
            headers,
            403,
            &json!({"error": "forbidden"}),
        );
    };

    // 1. Disk-first lookup if `static_dir` is available on disk
    if let Some(ref sdir) = srv.static_dir {
        let candidate = sdir.join(&rel);
        if let Ok(canon) = candidate.canonicalize() {
            if canon.starts_with(sdir) && canon.is_file() {
                if let Ok(meta) = fs::metadata(&canon) {
                    let mtime_ns = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    let size = meta.len();
                    let tag = format!("\"{mtime_ns}-{size}\"");
                    let ctype = disk_content_type(&rel);
                    if etag_matches(headers, &tag) {
                        return send_bytes(
                            srv,
                            method,
                            path,
                            headers,
                            304,
                            Bytes::new(),
                            ctype,
                            "no-cache",
                            Some(&tag),
                        );
                    }
                    if let Ok(bytes) = fs::read(&canon) {
                        return send_bytes(
                            srv,
                            method,
                            path,
                            headers,
                            200,
                            Bytes::from(bytes),
                            ctype,
                            "no-cache",
                            Some(&tag),
                        );
                    }
                }
            } else if !canon.starts_with(sdir) {
                return send_json(
                    srv,
                    method,
                    path,
                    headers,
                    403,
                    &json!({"error": "forbidden"}),
                );
            }
        }
    }

    // 2. Zero-copy compile-time embedded fallback
    if let Some(asset) = srv.embedded_map.get(rel.as_str()) {
        if etag_matches(headers, asset.etag) {
            return send_bytes(
                srv,
                method,
                path,
                headers,
                304,
                Bytes::new(),
                asset.content_type,
                "no-cache",
                Some(asset.etag),
            );
        }
        return send_bytes(
            srv,
            method,
            path,
            headers,
            200,
            Bytes::from_static(asset.bytes),
            asset.content_type,
            "no-cache",
            Some(asset.etag),
        );
    }

    send_json(
        srv,
        method,
        path,
        headers,
        404,
        &json!({"error": "not found"}),
    )
}

// ============================================================================
// Response Builders, ETag, Gzip & Header Utilities
// ============================================================================

fn apply_security_headers(hm: &mut HeaderMap, path: &str) {
    if path.starts_with("/team/") {
        hm.insert("x-mingyue-api", HeaderValue::from_static("2"));
    }
    if path.ends_with("/sw.js") || path == "sw.js" {
        hm.insert("service-worker-allowed", HeaderValue::from_static("/"));
    }
    hm.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    hm.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    hm.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    hm.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
}

fn is_compressible(ctype: &str) -> bool {
    let mime = ctype.split(';').next().unwrap_or("").trim();
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json"
                | "application/manifest+json"
                | "application/javascript"
                | "image/svg+xml"
                | "application/xml"
        )
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut wildcard = false;
    for hv in headers.get_all(ACCEPT_ENCODING) {
        let Ok(raw) = hv.to_str() else { continue };
        for item in raw.to_ascii_lowercase().split(',') {
            let mut parts = item.trim().split(';');
            let coding = parts.next().unwrap_or("").trim();
            if coding != "gzip" && coding != "*" {
                continue;
            }
            let mut q = 1.0_f64;
            for param in parts {
                if let Some((k, v)) = param.split_once('=') {
                    if k.trim() == "q" {
                        q = v.trim().parse::<f64>().unwrap_or(0.0);
                    }
                }
            }
            if coding == "gzip" {
                return q > 0.0 && q <= 1.0;
            }
            wildcard = q > 0.0 && q <= 1.0;
        }
    }
    wildcard
}

fn inm_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?:[^,"]|"[^"]*")+"#).expect("valid inm regex"))
}

fn etag_matches(headers: &HeaderMap, tag: &str) -> bool {
    let want = tag.strip_prefix("W/").unwrap_or(tag);
    for hv in headers.get_all(IF_NONE_MATCH) {
        let Ok(raw) = hv.to_str() else { continue };
        for m in inm_token_re().find_iter(raw) {
            let item = m.as_str().trim();
            if item == "*" {
                return true;
            }
            let norm = item.strip_prefix("W/").unwrap_or(item);
            if norm == want {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn send_bytes(
    srv: &ServerShared,
    method: &Method,
    path: &str,
    req_headers: &HeaderMap,
    mut status: u16,
    mut body: Bytes,
    ctype: &'static str,
    cache_ctrl: &'static str,
    tag: Option<&str>,
) -> Response {
    if status == 200 {
        if let Some(t) = tag {
            if etag_matches(req_headers, t) {
                status = 304;
            }
        }
    }

    let compressible = srv.gzip_enabled && is_compressible(ctype);
    let mut gzipped = false;

    if status != 304 && compressible && body.len() >= 1024 && accepts_gzip(req_headers) {
        let mut enc = GzEncoder::new(Vec::with_capacity(body.len() / 2), Compression::fast());
        if enc.write_all(&body).is_ok() {
            if let Ok(compressed) = enc.finish() {
                body = Bytes::from(compressed);
                gzipped = true;
            }
        }
    }

    let body_len = body.len();
    let out_body = if status == 304 || method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(body)
    };

    let mut resp = Response::new(out_body);
    *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let hm = resp.headers_mut();
    hm.insert(CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Some(t) = tag {
        if let Ok(hv) = HeaderValue::from_str(t) {
            hm.insert(ETAG, hv);
        }
    }
    if compressible {
        hm.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if status != 304 {
        if gzipped {
            hm.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        if let Ok(cl) = HeaderValue::from_str(&body_len.to_string()) {
            hm.insert(CONTENT_LENGTH, cl);
        }
    }
    hm.insert(CACHE_CONTROL, HeaderValue::from_static(cache_ctrl));
    apply_security_headers(hm, path);
    resp
}

fn send_json(
    srv: &ServerShared,
    method: &Method,
    path: &str,
    req_headers: &HeaderMap,
    status: u16,
    val: &Value,
) -> Response {
    let bytes = Bytes::from(serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec()));
    send_bytes(
        srv,
        method,
        path,
        req_headers,
        status,
        bytes,
        "application/json; charset=utf-8",
        "no-store",
        None,
    )
}

fn send_versioned_json(
    srv: &ServerShared,
    method: &Method,
    path: &str,
    req_headers: &HeaderMap,
    val: &Value,
    scope: &[u8],
) -> Response {
    let bytes = Bytes::from(serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec()));
    let tag = weak_etag(&bytes, scope);
    send_bytes(
        srv,
        method,
        path,
        req_headers,
        200,
        bytes,
        "application/json; charset=utf-8",
        "no-store",
        Some(&tag),
    )
}

fn extract_hostname(host_header: &str) -> String {
    let h = host_header.trim().to_ascii_lowercase();
    if let Some(rest) = h.strip_prefix('[') {
        if let Some((ipv6, _)) = rest.split_once(']') {
            return ipv6.to_string();
        }
        return h;
    }
    if h.matches(':').count() == 1 {
        if let Some((name, _)) = h.rsplit_once(':') {
            return name.to_string();
        }
    }
    h
}

fn parse_query_map(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let dk = urlencoding::decode(k)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| k.to_string());
        let dv = urlencoding::decode(v)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| v.to_string());
        out.insert(dk, dv);
    }
    out
}

fn filter_spectator_query(qmap: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::new();
    for (k, v) in qmap {
        if ALLOWED_SPECTATOR_Q.contains(&k.as_str()) && v.len() < 64 {
            parts.push(format!(
                "{}={}",
                urlencoding::encode(k),
                urlencoding::encode(v)
            ));
        }
    }
    parts.join("&")
}

/// Query local Tailscale logged-in owner (`tailscale status --json` with `CREATE_NO_WINDOW` on Windows).
fn tailnet_owner() -> Option<String> {
    let exe = which_bin("tailscale")?;
    let mut cmd = Command::new(exe);
    cmd.args(["status", "--json"]);
    configure_no_window_std(&mut cmd);
    let out = cmd.output().ok()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    let doc: Value = serde_json::from_str(&txt).ok()?;
    let uid = doc.get("Self")?.get("UserID")?;
    let uid_key = match uid {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    doc.get("User")?
        .get(&uid_key)?
        .get("LoginName")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn rfc2047_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)=\?([a-z0-9_-]+)\?([bq])\?([^?]+)\?=").expect("valid rfc2047 regex")
    })
}

/// Decode RFC 2047 encoded words (`=?utf-8?B?...?=` or `=?utf-8?Q?...?=`) in `Tailscale-User-Name`.
pub fn decode_rfc2047(input: &str) -> String {
    if !input.contains("=?") {
        return input.to_string();
    }
    let mut out = String::new();
    let mut last_end = 0usize;
    for caps in rfc2047_re().captures_iter(input) {
        let Some(m) = caps.get(0) else { continue };
        let between = &input[last_end..m.start()];
        if !between.trim().is_empty() || last_end == 0 {
            out.push_str(between);
        }
        let enc = caps.get(2).map(|x| x.as_str()).unwrap_or("q");
        let payload = caps.get(3).map(|x| x.as_str()).unwrap_or("");
        let decoded_bytes = if enc.eq_ignore_ascii_case("b") {
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap_or_else(|_| payload.as_bytes().to_vec())
        } else {
            decode_quoted_printable(payload)
        };
        out.push_str(&String::from_utf8_lossy(&decoded_bytes));
        last_end = m.end();
    }
    out.push_str(&input[last_end..]);
    out
}

fn decode_quoted_printable(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                        out.push(val);
                        i += 3;
                        continue;
                    }
                }
                out.push(b'=');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::SpectatorCache;

    #[test]
    fn spectator_cache_key_is_scoped_by_upstream() {
        let path = "/api/spectator/overview";
        let query = "town=alpha";
        let key_a = SpectatorCache::cache_key("https://a.example", path, query);
        let key_b = SpectatorCache::cache_key("https://b.example", path, query);

        assert_ne!(
            key_a, key_b,
            "changing town_url must not reuse the old server's cached body"
        );
        assert_eq!(
            key_a,
            SpectatorCache::cache_key("https://a.example", path, query)
        );
        assert!(key_a.ends_with("/api/spectator/overview?town=alpha"));
    }
}
