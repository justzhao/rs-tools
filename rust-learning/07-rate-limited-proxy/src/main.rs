//! # 07 多租户异步 HTTP 反向代理（rate-limited-proxy）
//!
//! 学习要点
//! - Tokio 异步：async/await、TcpListener、TcpStream 和 spawn 驱动并发网络任务。
//! - 手写 HTTP 连接池：checkout 取空闲连接或建立 TCP，读完响应后 checkin 归还连接。
//! - 共享状态：Arc 共享 AppState，Mutex 保护短时数据访问，并在 await 前释放锁。
//! - 限流与背压：每租户固定窗口计数，Semaphore 控制并发，等待超时后返回 503。
//! - 超时与熔断：timeout 限制整次上游操作，Closed/Open/HalfOpen 管理失败及单次试探。
//! - 反向代理：转发请求方法、路径、请求体和响应，过滤只适用于当前连接的 HTTP 头。
//!
//! 建议阅读顺序：proxy → AppState::allow_tenant → HttpPool → CircuitBreaker。
//! 运行 demo_proxy 和 demo_circuit_breaker，观察连接复用日志、429、503、504 及状态转换。

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use reqwest::{Client, Url};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

const WINDOW: Duration = Duration::from_secs(10);
const REQUESTS_PER_WINDOW: u32 = 5;
const MAX_IN_FLIGHT: usize = 8;
const COOLDOWN: Duration = Duration::from_secs(10);
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(3);
const QUEUE_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_REQUEST: usize = 1024 * 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

struct Tenant {
    start: Instant,
    count: u32,
}

enum CircuitState {
    Closed { failures: u32 },
    Open { until: Instant },
    HalfOpen { until: Instant },
}

struct CircuitBreaker {
    state: CircuitState,
    generation: u64,
}

impl CircuitBreaker {
    fn new() -> Self {
        Self {
            state: CircuitState::Closed { failures: 0 },
            generation: 0,
        }
    }

    fn admit(&mut self) -> Option<u64> {
        match self.state {
            CircuitState::Closed { .. } => Some(self.generation),
            CircuitState::Open { until } | CircuitState::HalfOpen { until }
                if Instant::now() >= until =>
            {
                // 冷却结束后只允许一个探测请求。探测被取消后也可在超时后再试。
                self.generation += 1;
                self.state = CircuitState::HalfOpen {
                    until: Instant::now() + UPSTREAM_TIMEOUT,
                };
                println!("circuit: HalfOpen (probe)");
                Some(self.generation)
            }
            _ => None,
        }
    }

    fn record(&mut self, generation: u64, failed: bool) {
        // 旧一代并发请求的迟到结果不能改变新的熔断状态。
        if generation != self.generation {
            return;
        }
        match self.state {
            CircuitState::Closed { failures } => {
                let failures = if failed { failures + 1 } else { 0 };
                if failures >= 3 {
                    self.open();
                } else {
                    self.state = CircuitState::Closed { failures };
                }
            }
            CircuitState::HalfOpen { .. } => {
                if failed {
                    self.open();
                } else {
                    self.generation += 1;
                    self.state = CircuitState::Closed { failures: 0 };
                    println!("circuit: Closed");
                }
            }
            CircuitState::Open { .. } => {}
        }
    }

    fn open(&mut self) {
        self.generation += 1;
        self.state = CircuitState::Open {
            until: Instant::now() + COOLDOWN,
        };
        println!("circuit: Open");
    }
}

struct AppState {
    upstream: Upstream,
    tenants: Mutex<HashMap<String, Tenant>>,
    breaker: Mutex<CircuitBreaker>,
    permits: Semaphore,
}

type ForwardResult = Result<Response, (StatusCode, &'static str)>;
type Connection = SendRequest<Full<Bytes>>;

// HTTP 使用自己管理的连接池，Hyper 仅负责单条连接上的 HTTP 协议编解码。
// HTTPS 保留通用客户端，交给 TLS 实现处理证书和加密传输。
enum Upstream {
    Http(HttpPool),
    Https { origin: String, client: Client },
}

impl Upstream {
    fn new(url: &Url) -> Result<Self, Box<dyn std::error::Error>> {
        let origin = url.as_str().trim_end_matches('/').to_owned();
        if url.scheme() == "http" {
            let authority = origin
                .strip_prefix("http://")
                .ok_or("invalid HTTP origin")?;
            let host = url
                .host_str()
                .ok_or("missing host")?
                .trim_matches(['[', ']']);
            let port = url.port_or_known_default().ok_or("missing port")?;
            Ok(Self::Http(HttpPool {
                host: host.to_owned(),
                port,
                authority: HeaderValue::from_str(authority)?,
                idle: Mutex::new(Vec::new()),
            }))
        } else {
            let client = Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            Ok(Self::Https { origin, client })
        }
    }

    async fn forward(
        &self,
        method: Method,
        target: &str,
        headers: HeaderMap,
        body: Bytes,
    ) -> ForwardResult {
        match self {
            Self::Http(pool) => pool.forward(method, target, headers, body).await,
            Self::Https { origin, client } => {
                let url = format!("{origin}{target}");
                forward_https(client, method, &url, headers, body).await
            }
        }
    }
}

struct HttpPool {
    host: String,
    port: u16,
    authority: HeaderValue,
    // 连接的发送端是独占的。取出时移出 Vec，归还时重新放回。
    idle: Mutex<Vec<Connection>>,
}

impl HttpPool {
    async fn checkout(&self) -> Result<Connection, (StatusCode, &'static str)> {
        loop {
            // MutexGuard 的生命周期在 await 前结束，避免持锁等待网络。
            let idle = self.idle.lock().unwrap().pop();
            let Some(mut connection) = idle else { break };
            if connection.ready().await.is_ok() {
                println!("pool: reuse TCP connection");
                return Ok(connection);
            }
            println!("pool: discard closed connection");
        }
        // 空闲连接用完了，建立新的 TCP 连接并对 HTTP/1.1 进行握手。
        let stream = TcpStream::connect((self.host.as_str(), self.port))
            .await
            .map_err(bad_gateway)?;
        let (sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(bad_gateway)?;
        // connection 这个 Future 持续驱动 socket 的读写，sender 用于发送请求。
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                eprintln!("upstream connection: {error}");
            }
        });
        println!("pool: establish TCP connection");
        Ok(sender)
    }

    fn checkin(&self, connection: Connection) {
        let mut idle = self.idle.lock().unwrap();
        if !connection.is_closed() && idle.len() < MAX_IN_FLIGHT {
            idle.push(connection);
            println!("pool: return connection, idle={}", idle.len());
        }
    }

    async fn forward(
        &self,
        method: Method,
        target: &str,
        mut headers: HeaderMap,
        body: Bytes,
    ) -> ForwardResult {
        let mut connection = self.checkout().await?;
        headers.insert(header::HOST, self.authority.clone());
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(target)
            .body(Full::new(body))
            .map_err(bad_gateway)?;
        *request.headers_mut() = headers;

        let response = connection
            .send_request(request)
            .await
            .map_err(bad_gateway)?;
        let status = response.status();
        let close = response
            .headers()
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|value| value.trim().eq_ignore_ascii_case("close"));
        let headers = forward_headers(response.headers());
        let mut body = response.into_body();
        let mut bytes = Vec::new();
        // 连接复用的前提是上一条 HTTP 响应被完整读完。
        // 读取 Frame 时只收集数据帧，失败或超限时 connection 将被直接 drop。
        while let Some(frame) = body.frame().await {
            if let Ok(chunk) = frame.map_err(bad_gateway)?.into_data() {
                if chunk.len() > MAX_RESPONSE - bytes.len() {
                    return Err((StatusCode::BAD_GATEWAY, "upstream response too large"));
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        if !close {
            self.checkin(connection);
        }
        Ok(buffered_response(status, headers, bytes))
    }
}

fn bad_gateway(error: impl std::fmt::Display) -> (StatusCode, &'static str) {
    eprintln!("upstream: {error}");
    (StatusCode::BAD_GATEWAY, "upstream unavailable")
}

impl AppState {
    fn new(url: &Url) -> Result<Self, Box<dyn std::error::Error>> {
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
        Ok(Self {
            upstream: Upstream::new(url)?,
            tenants: Mutex::new(HashMap::new()),
            breaker: Mutex::new(CircuitBreaker::new()),
            permits: Semaphore::new(MAX_IN_FLIGHT),
        })
    }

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
    let state = Arc::new(AppState::new(&url)?);
    let listener = TcpListener::bind(&address).await?;
    println!("proxy http://{address} -> {url}");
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
    // Semaphore 的 acquire().await 会等待容量；超出等待期限就返回 503，实现有界等待。
    let Ok(Ok(_permit)) = tokio::time::timeout(QUEUE_TIMEOUT, state.permits.acquire()).await else {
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
    let body = match tokio::time::timeout(UPSTREAM_TIMEOUT, to_bytes(body, MAX_REQUEST)).await {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return (StatusCode::PAYLOAD_TOO_LARGE, "request too large").into_response(),
        Err(_) => return (StatusCode::REQUEST_TIMEOUT, "request timeout").into_response(),
    };

    let headers = forward_headers(&parts.headers);
    // 在实际开始上游调用时才取得熔断令牌，避免前面的早返回占用唯一探测资格。
    let generation = {
        let mut breaker = state.breaker.lock().unwrap();
        breaker.admit()
    };
    let Some(generation) = generation else {
        return (StatusCode::SERVICE_UNAVAILABLE, "circuit open").into_response();
    };
    // timeout 包住取连接、发请求、读完整响应的整个异步操作。
    let result: Result<hyper::Response<Body>, (StatusCode, &str)> = match tokio::time::timeout(
        UPSTREAM_TIMEOUT,
        state.upstream.forward(parts.method, target, headers, body),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err((StatusCode::GATEWAY_TIMEOUT, "upstream timeout")),
    };
    match result {
        Ok(response) => {
            state
                .breaker
                .lock()
                .unwrap()
                .record(generation, response.status().is_server_error());
            response
        }
        Err((status, error)) => {
            state.breaker.lock().unwrap().record(generation, true);
            (status, error).into_response()
        }
    }
}

async fn forward_https(
    client: &Client,
    method: Method,
    target: &str,
    headers: HeaderMap,
    body: Bytes,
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
    Ok(buffered_response(status, headers, bytes))
}

fn buffered_response(status: StatusCode, headers: HeaderMap, bytes: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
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
    if request.uri().path() == "/delay" {
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    if request.uri().path() == "/slow" {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    if request.uri().path() == "/fail" {
        return (StatusCode::SERVICE_UNAVAILABLE, "demo upstream failed").into_response();
    }
    let message = format!("upstream: {} {}\n", request.method(), request.uri());
    (StatusCode::OK, message).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(client: &Client, base: &str, path: &str, tenant: &str) -> (StatusCode, String) {
        let response = client
            .get(format!("{base}{path}"))
            .header("x-tenant-id", tenant)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        println!("{tenant} {path} -> {status}: {}", body.trim());
        (status, body)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn demo_proxy() {
        // 两个真实 HTTP 服务都使用系统分配的端口，避免和正在运行的 main 冲突。
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}", upstream.local_addr().unwrap())).unwrap();
        let upstream_task = tokio::spawn(async move {
            axum::serve(upstream, Router::new().fallback(demo))
                .await
                .unwrap();
        });

        let state = Arc::new(AppState::new(&url).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().fallback(proxy).with_state(Arc::clone(&state));
        let proxy_task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()
            .unwrap();

        // 同一个连接可被后续请求复用，每个租户有各自的限流窗口。
        for _ in 0..REQUESTS_PER_WINDOW {
            let (status, body) = get(&client, &base, "/hello", "alice").await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body, "upstream: GET /hello\n");
        }
        assert_eq!(
            get(&client, &base, "/", "alice").await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(get(&client, &base, "/", "bob").await.0, StatusCode::OK);
        if let Upstream::Http(pool) = &state.upstream {
            assert_eq!(pool.idle.lock().unwrap().len(), 1);
        }

        // 先占满信号量，稳定模拟所有连接都在忙，再发送实际代理请求。
        let permits = state
            .permits
            .acquire_many(MAX_IN_FLIGHT as u32)
            .await
            .unwrap();
        assert_eq!(
            get(&client, &base, "/", "busy").await,
            (StatusCode::SERVICE_UNAVAILABLE, "proxy busy".into())
        );
        drop(permits);

        assert_eq!(
            get(&client, &base, "/slow", "timeout").await.0,
            StatusCode::GATEWAY_TIMEOUT
        );
        for _ in 0..2 {
            assert_eq!(
                get(&client, &base, "/fail", "failure").await.0,
                StatusCode::SERVICE_UNAVAILABLE
            );
        }
        assert_eq!(
            get(&client, &base, "/", "probe").await,
            (StatusCode::SERVICE_UNAVAILABLE, "circuit open".into())
        );
        assert!(matches!(
            state.breaker.lock().unwrap().state,
            CircuitState::Open { .. }
        ));

        proxy_task.abort();
        upstream_task.abort();
    }

    #[test]
    fn demo_circuit_breaker() {
        let mut breaker = CircuitBreaker::new();
        for _ in 0..3 {
            let generation = breaker.admit().unwrap();
            breaker.record(generation, true);
        }
        assert!(breaker.admit().is_none());

        // 直接令冷却时间到期，测试无需等待十秒钟。
        breaker.state = CircuitState::Open {
            until: Instant::now(),
        };
        let probe = breaker.admit().unwrap();
        assert!(matches!(breaker.state, CircuitState::HalfOpen { .. }));
        assert!(breaker.admit().is_none());
        breaker.record(probe, false);
        assert!(matches!(
            breaker.state,
            CircuitState::Closed { failures: 0 }
        ));
        assert!(breaker.admit().is_some());
    }
}
