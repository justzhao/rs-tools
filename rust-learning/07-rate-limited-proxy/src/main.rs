use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use reqwest::{Client, Url};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

const WINDOW: Duration = Duration::from_secs(10);
const REQUESTS_PER_WINDOW: u32 = 5;
const MAX_IN_FLIGHT: usize = 8;
const COOLDOWN: Duration = Duration::from_secs(10);
const MAX_REQUEST: usize = 1024 * 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

struct Tenant {
    start: Instant,
    count: u32,
}

#[derive(Default)]
struct CircuitBreaker {
    failures: u32,
    open_until: Option<Instant>,
}

impl CircuitBreaker {
    fn allows_request(&mut self) -> bool {
        match self.open_until {
            Some(until) if Instant::now() < until => false,
            Some(_) => {
                self.open_until = None;
                self.failures = 0;
                true
            }
            None => true,
        }
    }

    fn record(&mut self, failed: bool) {
        if failed {
            self.failures += 1;
            if self.failures >= 3 {
                self.open_until = Some(Instant::now() + COOLDOWN);
            }
        } else {
            self.failures = 0;
        }
    }
}

struct AppState {
    upstream: String,
    client: Client,
    tenants: Mutex<HashMap<String, Tenant>>,
    breaker: Mutex<CircuitBreaker>,
    permits: Semaphore,
}

impl AppState {
    fn allow_tenant(&self, tenant: &str) -> bool {
        let now = Instant::now();
        let mut tenants = self.tenants.lock().unwrap();
        tenants.retain(|_, tenant| now.duration_since(tenant.start) < WINDOW);
        let entry = tenants.entry(tenant.to_owned()).or_insert(Tenant {
            start: now,
            count: 0,
        });
        if entry.count >= REQUESTS_PER_WINDOW {
            return false;
        }
        entry.count += 1;
        true
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:8082".to_owned());
    let upstream = match args.next() {
        Some(url) => url,
        None => {
            // 独立运行时自动提供演示后端，无需启动其他项目。
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("http://{}", listener.local_addr()?);
            tokio::spawn(async move {
                if let Err(error) = axum::serve(listener, Router::new().fallback(demo)).await {
                    eprintln!("demo upstream: {error}");
                }
            });
            url
        }
    };
    let url = Url::parse(&upstream)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("上游地址须为 HTTP(S) origin，例如 http://127.0.0.1:9000".into());
    }

    // 共享一个 Reqwest Client，内部连接池会自动复用 TCP 连接。
    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .connect_timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let state = Arc::new(AppState {
        upstream: url.as_str().trim_end_matches('/').to_owned(),
        client,
        tenants: Mutex::new(HashMap::new()),
        breaker: Mutex::new(CircuitBreaker::default()),
        permits: Semaphore::new(MAX_IN_FLIGHT),
    });
    let listener = TcpListener::bind(&address).await?;
    println!("proxy http://{address} -> {}", state.upstream);
    axum::serve(listener, Router::new().fallback(proxy).with_state(state)).await?;
    Ok(())
}

async fn proxy(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let tenant = request
        .headers()
        .get("x-tenant-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("default");
    if !state.allow_tenant(tenant) {
        return (StatusCode::TOO_MANY_REQUESTS, "tenant rate limit").into_response();
    }
    if !state.breaker.lock().unwrap().allows_request() {
        return (StatusCode::SERVICE_UNAVAILABLE, "circuit open").into_response();
    }
    // 信号量限制同时处理的请求数量，满载时立即返回 503。
    let Ok(_permit) = state.permits.try_acquire() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "proxy busy").into_response();
    };

    let (parts, body) = request.into_parts();
    if parts.method == Method::CONNECT {
        return (StatusCode::METHOD_NOT_ALLOWED, "CONNECT unsupported").into_response();
    }
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let url = format!("{}{target}", state.upstream);
    let body = match tokio::time::timeout(Duration::from_secs(3), to_bytes(body, MAX_REQUEST)).await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return (StatusCode::PAYLOAD_TOO_LARGE, "request too large").into_response(),
        Err(_) => return (StatusCode::REQUEST_TIMEOUT, "request timeout").into_response(),
    };

    let headers = forward_headers(&parts.headers);
    let result = forward(&state.client, parts.method, &url, headers, body.to_vec()).await;
    match result {
        Ok(response) => {
            state
                .breaker
                .lock()
                .unwrap()
                .record(response.status().is_server_error());
            response
        }
        Err((status, error)) => {
            state.breaker.lock().unwrap().record(true);
            (status, error).into_response()
        }
    }
}

async fn forward(
    client: &Client,
    method: Method,
    target: &str,
    headers: HeaderMap,
    body: Vec<u8>,
) -> Result<Response, (StatusCode, &'static str)> {
    let mut upstream = client
        .request(method, target)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(upstream_error)?;
    let status = upstream.status();
    let headers = forward_headers(upstream.headers());
    let mut bytes = Vec::new();
    while let Some(chunk) = upstream.chunk().await.map_err(upstream_error)? {
        if chunk.len() > MAX_RESPONSE - bytes.len() {
            return Err((StatusCode::BAD_GATEWAY, "upstream response too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    Ok(response)
}

fn upstream_error(error: reqwest::Error) -> (StatusCode, &'static str) {
    eprintln!("upstream: {error}");
    if error.is_timeout() {
        (StatusCode::GATEWAY_TIMEOUT, "upstream timeout")
    } else {
        (StatusCode::BAD_GATEWAY, "upstream unavailable")
    }
}

fn forward_headers(source: &HeaderMap) -> HeaderMap {
    // Hop-by-hop 头部属于当前连接，由代理重新生成。
    let connection_headers: Vec<HeaderName> = source
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|value| HeaderName::from_bytes(value.trim().as_bytes()).ok())
        .collect();
    let mut headers = HeaderMap::new();
    for (name, value) in source {
        if matches!(
            name.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "host"
                | "content-length"
        ) || connection_headers.contains(name)
        {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    headers
}

async fn demo(request: Request) -> Response {
    if request.uri().path() == "/slow" {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    if request.uri().path() == "/fail" {
        return (StatusCode::SERVICE_UNAVAILABLE, "demo upstream failed").into_response();
    }
    let message = format!("upstream: {} {}\n", request.method(), request.uri());
    (StatusCode::OK, message).into_response()
}
