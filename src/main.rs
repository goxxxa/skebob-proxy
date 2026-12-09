use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{Request, Response, StatusCode},
    routing::any,
    Router,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::net::TcpListener;

const UPSTREAM_URL: &str = "http://127.0.0.1:15721";
const LISTEN_ADDR: &str = "127.0.0.1:15725";
const BLOAT_TOOLS: &[&str] = &["artifacts", "repl", "web_search", "web_fetch"];

#[derive(Clone)]
struct AppState {
    client: reqwest::Client,
}

#[tokio::main]
async fn main() {
    let state = AppState {
        client: reqwest::Client::new(),
    };

    let app = Router::new()
        .route("/{*path}", any(proxy_handler))
        .with_state(Arc::new(state));

    let listener = TcpListener::bind(LISTEN_ADDR)
        .await
        .expect("Failed to bind port 15725");

    println!("Strip proxy listening on http://{LISTEN_ADDR} -> {UPSTREAM_URL}");
    axum::serve(listener, app).await.unwrap();
}

async fn proxy_handler(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("{UPSTREAM_URL}{path_and_query}");

    let mut headers = req.headers().clone();
    headers.remove("host");
    headers.remove("content-length");

    let raw_body = to_bytes(req.into_body(), 10 * 1024 * 1024)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    let body_bytes = if let Ok(mut payload) = serde_json::from_slice::<Value>(&raw_body) {
        if let Some(obj) = payload.as_object_mut() {
            // 1. Заменяем тяжёлый системный промпт Claude Desktop
            if obj.contains_key("system") {
                obj.insert("system".to_string(), json!("You are a helpful assistant."));
            }

            // 2. Вырезаем встроенные инструменты, не трогая MCP
            if let Some(Value::Array(tools)) = obj.get_mut("tools") {
                tools.retain(|tool| {
                    tool.get("name")
                        .and_then(Value::as_str)
                        .map(|name| !BLOAT_TOOLS.contains(&name))
                        .unwrap_or(true)
                });
            }
        }
        serde_json::to_vec(&payload).unwrap_or_else(|_| raw_body.to_vec())
    } else {
        raw_body.to_vec()
    };

    let upstream_resp = state
        .client
        .request(method, &target_url)
        .headers(headers)
        .body(body_bytes)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;

    let mut resp_builder = Response::builder().status(upstream_resp.status());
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
