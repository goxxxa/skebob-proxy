use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{Request, Response, StatusCode},
    response::Html,
    routing::{any, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, sync::RwLock};

const DEFAULT_UPSTREAM_URL: &str = "http://127.0.0.1:15721";
const LISTEN_ADDR: &str = "127.0.0.1:15725";
const DEFAULT_SYSTEM_REPLACEMENT: &str = "You are a helpful assistant.";
const DEFAULT_BLOAT_TOOLS: &[&str] = &["artifacts", "repl", "web_search", "web_fetch"];
const MAX_LOGS: usize = 100;
const UI_HTML: &str = include_str!("ui.html");

#[derive(Clone)]
struct AppState {
    client: reqwest::Client,
    config: Arc<RwLock<ProxyConfig>>,
    stats: Arc<RwLock<ProxyStats>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ProxyConfig {
    upstream_url: String,
    strip_system: bool,
    system_replacement: String,
    strip_tools: bool,
    bloat_tools: Vec<String>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            upstream_url: DEFAULT_UPSTREAM_URL.to_string(),
            strip_system: true,
            system_replacement: DEFAULT_SYSTEM_REPLACEMENT.to_string(),
            strip_tools: true,
            bloat_tools: DEFAULT_BLOAT_TOOLS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

#[derive(Clone, Serialize, Default)]
struct ProxyStats {
    total_requests: u64,
    total_saved_bytes: u64,
    total_removed_tools: u64,
    logs: VecDeque<RequestLogEntry>,
}

#[derive(Clone, Serialize)]
struct RequestLogEntry {
    timestamp_ms: u64,
    method: String,
    path: String,
    status: u16,
    duration_ms: u64,
    original_bytes: usize,
    stripped_bytes: usize,
    saved_bytes: usize,
    removed_tools: Vec<String>,
    system_stripped: bool,
}

#[derive(Serialize)]
struct UiStateResponse {
    listen_addr: &'static str,
    config: ProxyConfig,
    stats: ProxyStats,
}

#[derive(Deserialize)]
struct TestRequest {
    forward: bool,
}

#[derive(Serialize)]
struct TestResponse {
    original_bytes: usize,
    stripped_bytes: usize,
    saved_bytes: usize,
    removed_tools: Vec<String>,
    system_stripped: bool,
    upstream_status: Option<u16>,
    stripped_payload: Value,
}

struct StripResult {
    bytes: Vec<u8>,
    removed_tools: Vec<String>,
    system_stripped: bool,
}

#[tokio::main]
async fn main() {
    let state = AppState {
        client: reqwest::Client::new(),
        config: Arc::new(RwLock::new(ProxyConfig::default())),
        stats: Arc::new(RwLock::new(ProxyStats::default())),
    };

    let app = Router::new()
        .route("/_ui", get(ui_page))
        .route("/_ui/", get(ui_page))
        .route("/_ui/api/state", get(get_ui_state))
        .route("/_ui/api/config", post(update_config))
        .route("/_ui/api/clear", post(clear_logs))
        .route("/_ui/api/test", post(run_test_request))
        .route("/", any(proxy_handler))
        .route("/{*path}", any(proxy_handler))
        .with_state(Arc::new(state));

    let listener = TcpListener::bind(LISTEN_ADDR)
        .await
        .expect("Failed to bind port 15725");

    println!("Strip proxy listening on http://{LISTEN_ADDR} -> {DEFAULT_UPSTREAM_URL}");
    println!("Web UI available at http://{LISTEN_ADDR}/_ui");
    axum::serve(listener, app).await.unwrap();
}

async fn ui_page() -> Html<&'static str> {
    Html(UI_HTML)
}

async fn get_ui_state(State(state): State<Arc<AppState>>) -> Json<UiStateResponse> {
    let config = state.config.read().await.clone();
    let stats = state.stats.read().await.clone();
    Json(UiStateResponse {
        listen_addr: LISTEN_ADDR,
        config,
        stats,
    })
}

async fn update_config(
    State(state): State<Arc<AppState>>,
    Json(mut new_config): Json<ProxyConfig>,
) -> Result<StatusCode, StatusCode> {
    new_config.upstream_url = new_config.upstream_url.trim_end_matches('/').to_string();
    if new_config.upstream_url.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    *state.config.write().await = new_config;
    Ok(StatusCode::OK)
}

async fn clear_logs(State(state): State<Arc<AppState>>) -> StatusCode {
    let mut stats = state.stats.write().await;
    stats.logs.clear();
    StatusCode::OK
}

async fn run_test_request(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TestRequest>,
) -> Json<TestResponse> {
    let started = Instant::now();
    let config = state.config.read().await.clone();

    let sample = json!({
        "model": "claude-sonnet-4-20250514",
        "system": "You are Claude, an AI assistant created by Anthropic. Here is a very long system prompt with extensive instructions, formatting guidelines, artifact usage rules, and safety policies designed to simulate Claude Desktop system prompt bloat.",
        "tools": [
            { "name": "artifacts", "description": "Create artifacts" },
            { "name": "web_search", "description": "Search the web" },
            { "name": "my_mcp_tool", "description": "Custom MCP tool that must be preserved" }
        ],
        "messages": [
            { "role": "user", "content": "Hello!" }
        ]
    });

    let raw_bytes = serde_json::to_vec(&sample).unwrap_or_default();
    let original_bytes = raw_bytes.len();
    let stripped = strip_payload(&raw_bytes, &config);
    let stripped_bytes = stripped.bytes.len();
    let saved_bytes = original_bytes.saturating_sub(stripped_bytes);
    let stripped_payload =
        serde_json::from_slice::<Value>(&stripped.bytes).unwrap_or(Value::Null);

    let upstream_status = if req.forward {
        let target_url = format!("{}/v1/messages", config.upstream_url);
        match state
            .client
            .post(&target_url)
            .header("content-type", "application/json")
            .timeout(Duration::from_secs(3))
            .body(stripped.bytes)
            .send()
            .await
        {
            Ok(resp) => Some(resp.status().as_u16()),
            Err(_) => Some(StatusCode::BAD_GATEWAY.as_u16()),
        }
    } else {
        None
    };

    record_log(
        &state.stats,
        RequestLogEntry {
            timestamp_ms: now_millis(),
            method: "POST".to_string(),
            path: "/v1/messages (test)".to_string(),
            status: upstream_status.unwrap_or(200),
            duration_ms: started.elapsed().as_millis() as u64,
            original_bytes,
            stripped_bytes,
            saved_bytes,
            removed_tools: stripped.removed_tools.clone(),
            system_stripped: stripped.system_stripped,
        },
    )
    .await;

    Json(TestResponse {
        original_bytes,
        stripped_bytes,
        saved_bytes,
        removed_tools: stripped.removed_tools,
        system_stripped: stripped.system_stripped,
        upstream_status,
        stripped_payload,
    })
}

async fn proxy_handler(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    let started = Instant::now();
    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();

    let config = state.config.read().await.clone();
    let target_url = format!("{}{}", config.upstream_url, path_and_query);

    let mut headers = req.headers().clone();
    headers.remove("host");
    headers.remove("content-length");

    let raw_body = to_bytes(req.into_body(), 10 * 1024 * 1024)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    let original_bytes = raw_body.len();
    let stripped = strip_payload(&raw_body, &config);
    let stripped_bytes = stripped.bytes.len();
    let saved_bytes = original_bytes.saturating_sub(stripped_bytes);

    let upstream_result = state
        .client
        .request(method.clone(), &target_url)
        .headers(headers)
        .body(stripped.bytes)
        .send()
        .await;

    let upstream_resp = match upstream_result {
        Ok(resp) => resp,
        Err(_) => {
            record_log(
                &state.stats,
                RequestLogEntry {
                    timestamp_ms: now_millis(),
                    method: method.to_string(),
                    path: path_and_query,
                    status: StatusCode::BAD_GATEWAY.as_u16(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    original_bytes,
                    stripped_bytes,
                    saved_bytes,
                    removed_tools: stripped.removed_tools,
                    system_stripped: stripped.system_stripped,
                },
            )
            .await;
            return Err(StatusCode::BAD_GATEWAY);
        }
    };

    let status = upstream_resp.status();
    record_log(
        &state.stats,
        RequestLogEntry {
            timestamp_ms: now_millis(),
            method: method.to_string(),
            path: path_and_query,
            status: status.as_u16(),
            duration_ms: started.elapsed().as_millis() as u64,
            original_bytes,
            stripped_bytes,
            saved_bytes,
            removed_tools: stripped.removed_tools,
            system_stripped: stripped.system_stripped,
        },
    )
    .await;

    let mut resp_builder = Response::builder().status(status);
    for (k, v) in upstream_resp.headers() {
        if k.as_str() != "transfer-encoding" {
            resp_builder = resp_builder.header(k, v);
        }
    }

    // Потоковая передача ответа без буферизации
    let stream = upstream_resp.bytes_stream();
    resp_builder
        .body(Body::from_stream(stream))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn strip_payload(raw_body: &[u8], config: &ProxyConfig) -> StripResult {
    let mut removed_tools = Vec::new();
    let mut system_stripped = false;

    let bytes = if let Ok(mut payload) = serde_json::from_slice::<Value>(raw_body) {
        if let Some(obj) = payload.as_object_mut() {
            // 1. Заменяем тяжёлый системный промпт Claude Desktop
            if config.strip_system && obj.contains_key("system") {
                obj.insert("system".to_string(), json!(config.system_replacement));
                system_stripped = true;
            }

            // 2. Вырезаем встроенные инструменты, не трогая MCP
            if config.strip_tools {
                if let Some(Value::Array(tools)) = obj.get_mut("tools") {
                    tools.retain(|tool| {
                        let Some(name) = tool.get("name").and_then(Value::as_str) else {
                            return true;
                        };
                        if config.bloat_tools.iter().any(|b| b == name) {
                            removed_tools.push(name.to_string());
                            false
                        } else {
                            true
                        }
                    });
                }
            }
        }
        serde_json::to_vec(&payload).unwrap_or_else(|_| raw_body.to_vec())
    } else {
        raw_body.to_vec()
    };

    StripResult {
        bytes,
        removed_tools,
        system_stripped,
    }
}

async fn record_log(stats: &RwLock<ProxyStats>, entry: RequestLogEntry) {
    let mut guard = stats.write().await;
    guard.total_requests += 1;
    guard.total_saved_bytes += entry.saved_bytes as u64;
    guard.total_removed_tools += entry.removed_tools.len() as u64;
    guard.logs.push_front(entry);
    guard.logs.truncate(MAX_LOGS);
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
