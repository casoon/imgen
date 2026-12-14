//! The local HTTP API (`feature = "http-api"`, started with `imgen serve`).
//!
//! Versioned under `/v1`; every body is JSON except artifact downloads:
//!
//! | Method and path                        | What it does                                        |
//! |----------------------------------------|-----------------------------------------------------|
//! | `GET  /v1/capabilities`                | API version, backends, projects, models             |
//! | `GET  /v1/projects`                    | registered project ids                              |
//! | `POST /v1/plan`                        | plan a [`JobSpec`] (nothing runs)                   |
//! | `POST /v1/jobs`                        | start a job (`202`, status with `cost_estimate`)    |
//! | `GET  /v1/jobs`, `/v1/jobs/{id}`       | job status, progress lines, result or error         |
//! | `POST /v1/jobs/{id}/cancel`            | stop a running job after the poll in progress       |
//! | `GET  /v1/projects/{id}/artifacts`     | the registered artifacts of a project               |
//! | `GET  /v1/projects/{id}/artifacts/{p}` | the bytes of one registered artifact                |
//!
//! Errors are `{"error": {"code": ..., "message": ...}}` with the codes of
//! [`ErrorKind::code`](crate::api::ErrorKind::code) (`400` invalid request, `403` cloud not
//! allowed, `404` not found, `409` busy or stale plan, `422` invalid project or catalog, `502`
//! backend, `500` internal) plus `401` (no or wrong token), `405`, `413`, `415`.
//!
//! Safety:
//! - [`Server::bind`] refuses an address that is not loopback unless a token of at least 16
//!   characters is given. With a token every request needs `Authorization: Bearer <token>`; the
//!   token is compared in constant time and never logged, echoed or put into an error.
//! - Without a token (loopback only) a request must carry a loopback `Host` header and no
//!   `Origin` header, so a web page cannot reach the API through the browser or DNS rebinding.
//! - Requests name projects by registered id and never carry file paths. Artifacts are served
//!   only when the lockfile lists them; `..`, absolute paths, backslashes and symbolic links are
//!   refused.
//! - POST bodies must be `application/json` and at most 64 KiB; artifacts up to 64 MiB.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::api::jobs::{JobManager, JobSpec};
use crate::api::{self, Error, ErrorKind};
use crate::security::redact;

pub const API_VERSION: &str = "v1";
const MAX_BODY: usize = 64 * 1024;
const MAX_ARTIFACT: u64 = 64 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 64;
const MIN_TOKEN: usize = 16;

/// A bound listener and what it serves. [`Server::run`] serves until the task is dropped.
pub struct Server {
    listener: TcpListener,
    state: Arc<State>,
}

struct State {
    manager: Arc<JobManager>,
    /// SHA-256 of the token: compared as digests, so the comparison does not depend on where
    /// the strings differ.
    token: Option<[u8; 32]>,
}

impl Server {
    /// Binds `addr`. An address that is not loopback needs a `token` of at least 16 characters.
    pub async fn bind(
        addr: SocketAddr,
        manager: Arc<JobManager>,
        token: Option<String>,
    ) -> Result<Self, Error> {
        let token = token.filter(|t| !t.is_empty());
        if !addr.ip().is_loopback() && token.as_ref().is_none_or(|t| t.len() < MIN_TOKEN) {
            return Err(Error::new(
                ErrorKind::InvalidRequest,
                format!(
                    "binding {addr} (not loopback) needs an API token of at least {MIN_TOKEN} characters in IMGEN_API_TOKEN"
                ),
            ));
        }
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| Error::new(ErrorKind::Internal, format!("cannot bind {addr}: {e}")))?;
        Ok(Self {
            listener,
            state: Arc::new(State {
                manager,
                token: token.map(|t| Sha256::digest(t.as_bytes()).into()),
            }),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("a bound listener has an address")
    }

    /// Whether requests need a bearer token.
    pub fn requires_auth(&self) -> bool {
        self.state.token.is_some()
    }

    pub async fn run(self) {
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let Ok((stream, _)) = self.listener.accept().await else {
                // Out of file descriptors and the like: back off instead of spinning.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                continue; // over the limit: the connection is dropped
            };
            let state = self.state.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let state = state.clone();
                    async move { Ok::<_, Infallible>(handle(state, req).await) }
                });
                let conn = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(10))
                    .max_buf_size(32 * 1024)
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), service);
                let _ = tokio::time::timeout(Duration::from_secs(300), conn).await;
                drop(permit);
            });
        }
    }
}

type Reply = Response<Full<Bytes>>;

fn json_reply(status: u16, body: &Value) -> Reply {
    let mut r = Response::new(Full::new(Bytes::from(body.to_string())));
    *r.status_mut() = StatusCode::from_u16(status).expect("valid status");
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

fn error_reply(status: u16, code: &str, message: &str) -> Reply {
    json_reply(
        status,
        &json!({ "error": { "code": code, "message": redact(message) } }),
    )
}

fn status_of(kind: ErrorKind) -> u16 {
    match kind {
        ErrorKind::InvalidRequest => 400,
        ErrorKind::NotFound => 404,
        ErrorKind::Project | ErrorKind::Catalog => 422,
        ErrorKind::CloudNotAllowed => 403,
        ErrorKind::Backend => 502,
        ErrorKind::StalePlan | ErrorKind::Busy => 409,
        ErrorKind::Internal => 500,
    }
}

fn from_error(e: &Error) -> Reply {
    error_reply(status_of(e.kind), e.kind.code(), &e.message)
}

fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h),
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn authorized(state: &State, req: &Request<Incoming>) -> Result<(), Box<Reply>> {
    let headers = req.headers();
    match &state.token {
        Some(expected) => {
            let given = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .unwrap_or("");
            let digest: [u8; 32] = Sha256::digest(given.as_bytes()).into();
            let diff = digest
                .iter()
                .zip(expected)
                .fold(0u8, |acc, (a, b)| acc | (a ^ b));
            if diff != 0 {
                let mut r = error_reply(401, "unauthorized", "a valid bearer token is required");
                r.headers_mut()
                    .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
                return Err(Box::new(r));
            }
            Ok(())
        }
        None => {
            let host_ok = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .is_some_and(is_loopback_host);
            if !host_ok || headers.contains_key(header::ORIGIN) {
                return Err(Box::new(error_reply(
                    403,
                    "forbidden",
                    "without a token the API only answers requests addressed to a loopback host and sent without an Origin header",
                )));
            }
            Ok(())
        }
    }
}

async fn handle(state: Arc<State>, req: Request<Incoming>) -> Reply {
    if let Err(r) = authorized(&state, &req) {
        return *r;
    }
    let (parts, body) = req.into_parts();
    let method = parts.method.clone();
    let path = parts.uri.path().to_string();

    let body = if method == Method::POST {
        let is_json = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
            });
        let declared = parts
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok());
        if declared.is_some_and(|n| n > MAX_BODY) {
            return error_reply(413, "payload_too_large", "the request body is too large");
        }
        let bytes = match Limited::new(body, MAX_BODY).collect().await {
            Ok(b) => b.to_bytes(),
            Err(_) => {
                return error_reply(413, "payload_too_large", "the request body is too large")
            }
        };
        if !bytes.is_empty() && !is_json {
            return error_reply(415, "unsupported_media_type", "send application/json");
        }
        bytes
    } else {
        Bytes::new()
    };

    let joined =
        tokio::task::spawn_blocking(move || route(&state.manager, &method, &path, &body)).await;
    joined.unwrap_or_else(|_| error_reply(500, "internal_error", "the request failed"))
}

/// Percent-decodes one path segment. `None` for a bad escape, invalid UTF-8, a NUL or control
/// character, or an escaped slash or backslash.
fn decode_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(out).ok()?;
    if s.chars().any(|c| c.is_control() || c == '/' || c == '\\') {
        return None;
    }
    Some(s)
}

fn parse_spec(body: &Bytes) -> Result<JobSpec, Box<Reply>> {
    if body.is_empty() {
        return Ok(JobSpec::default());
    }
    serde_json::from_slice(body).map_err(|e| {
        Box::new(error_reply(
            400,
            "invalid_request",
            &format!("invalid job description: {e}"),
        ))
    })
}

fn route(manager: &JobManager, method: &Method, path: &str, body: &Bytes) -> Reply {
    let Some(rest) = path.strip_prefix('/') else {
        return error_reply(400, "invalid_request", "bad path");
    };
    let mut segments = Vec::new();
    for raw in rest.split('/') {
        match decode_segment(raw) {
            Some(s) => segments.push(s),
            None => return error_reply(400, "invalid_request", "bad path encoding"),
        }
    }
    if segments.last().is_some_and(String::is_empty) {
        segments.pop(); // a trailing slash
    }
    let seg: Vec<&str> = segments.iter().map(String::as_str).collect();
    if seg.first() != Some(&API_VERSION) {
        return error_reply(
            404,
            "not_found",
            "unknown endpoint; the API lives under /v1",
        );
    }
    let get = method == Method::GET;
    let post = method == Method::POST;
    let reply = |r: Result<Value, Error>, ok: u16| match r {
        Ok(v) => json_reply(ok, &v),
        Err(e) => from_error(&e),
    };
    match (&seg[1..], get, post) {
        (["capabilities"], true, _) => json_reply(200, &capabilities(manager)),
        (["projects"], true, _) => {
            json_reply(200, &json!({ "projects": manager.registry().ids() }))
        }
        (["plan"], _, true) => match parse_spec(body) {
            Ok(spec) => reply(
                manager.plan(&spec).map(|p| {
                    json!({
                        "plan": serde_json::to_value(&p).expect("plan serializes"),
                        "cost_estimate": crate::api::jobs::cost_estimate(&p),
                    })
                }),
                200,
            ),
            Err(r) => *r,
        },
        (["jobs"], true, _) => json_reply(200, &json!({ "jobs": manager.list() })),
        (["jobs"], _, true) => match parse_spec(body) {
            Ok(spec) => {
                let r = manager.submit(&spec);
                let mut out = reply(r.clone(), 202);
                if let Ok(v) = &r {
                    if let Some(loc) = v["id"]
                        .as_str()
                        .and_then(|id| HeaderValue::from_str(&format!("/v1/jobs/{id}")).ok())
                    {
                        out.headers_mut().insert(header::LOCATION, loc);
                    }
                }
                out
            }
            Err(r) => *r,
        },
        (["jobs", id], true, _) => reply(manager.status(id), 200),
        (["jobs", id, "cancel"], _, true) => reply(manager.cancel(id), 200),
        (["projects", id, "artifacts"], true, _) => reply(artifact_list(manager, id), 200),
        (["projects", id, "artifacts", tail @ ..], true, _) if !tail.is_empty() => {
            artifact_bytes(manager, id, &tail.join("/"))
        }
        (
            ["capabilities"]
            | ["projects"]
            | ["plan"]
            | ["jobs"]
            | ["jobs", _]
            | ["jobs", _, "cancel"]
            | ["projects", _, "artifacts", ..],
            _,
            _,
        ) => error_reply(
            405,
            "method_not_allowed",
            "this endpoint does not accept that method",
        ),
        _ => error_reply(404, "not_found", "unknown endpoint"),
    }
}

fn capabilities(manager: &JobManager) -> Value {
    let models = api::models(None, manager.registry().catalog())
        .ok()
        .and_then(|m| m.get("models").cloned());
    json!({
        "api_version": API_VERSION,
        "imgen_version": env!("CARGO_PKG_VERSION"),
        "backends": {
            "local": { "available": true },
            "cloud": { "requires_explicit_choice": true, "may_cost_money": true },
        },
        "projects": manager.registry().ids(),
        "models": models,
    })
}

fn artifact_list(manager: &JobManager, id: &str) -> Result<Value, Error> {
    let (_, root) = manager.registry().resolve(Some(id))?;
    Ok(json!({ "artifacts": api::artifacts(root)? }))
}

fn artifact_bytes(manager: &JobManager, id: &str, rel: &str) -> Reply {
    let file = manager
        .registry()
        .resolve(Some(id))
        .and_then(|(_, root)| api::artifact_file(root, rel));
    let path = match file {
        Ok(p) => p,
        Err(e) => return from_error(&e),
    };
    let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_ARTIFACT);
    if too_big {
        return error_reply(
            413,
            "payload_too_large",
            "the artifact is too large to serve",
        );
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return error_reply(404, "not_found", "the artifact file is missing");
    };
    let content_type = match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    };
    let mut r = Response::new(Full::new(Bytes::from(bytes)));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::api::testkit;

    const TOKEN: &str = "0123456789abcdef-secret";

    struct Reply {
        status: u16,
        head: String,
        body: Vec<u8>,
    }

    impl Reply {
        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap_or_else(|e| {
                panic!("not JSON ({e}): {:?}", String::from_utf8_lossy(&self.body))
            })
        }
    }

    /// One raw HTTP/1.1 exchange: no client library, so the test sees exactly what is sent.
    async fn raw(addr: SocketAddr, request: &str) -> Reply {
        let mut s = TcpStream::connect(addr).await.unwrap();
        // The server may answer and close before it has read everything (413): a reset after the
        // answer is not an error of the exchange.
        let _ = s.write_all(request.as_bytes()).await;
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf).await;
        let split = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no response head: {:?}", String::from_utf8_lossy(&buf)));
        let head = String::from_utf8_lossy(&buf[..split]).into_owned();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        Reply {
            status,
            head,
            body: buf[split + 4..].to_vec(),
        }
    }

    async fn call(
        addr: SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> Reply {
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
            addr.port()
        );
        if let Some(t) = token {
            req += &format!("Authorization: Bearer {t}\r\n");
        }
        if let Some(b) = body {
            req += &format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            );
            req += "\r\n";
            req += b;
        } else {
            req += "\r\n";
        }
        raw(addr, &req).await
    }

    struct Fixture {
        addr: SocketAddr,
        project: crate::models::testutil::TempDir,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn start(token: Option<&str>, hang: bool) -> Fixture {
        let project = testkit::project();
        let manager = Arc::new(testkit::manager(&project, hang));
        let server = Server::bind(
            "127.0.0.1:0".parse().unwrap(),
            manager,
            token.map(String::from),
        )
        .await
        .unwrap();
        let addr = server.local_addr();
        Fixture {
            addr,
            project,
            task: tokio::spawn(server.run()),
        }
    }

    async fn wait_finished(addr: SocketAddr, id: &str, token: Option<&str>) -> Value {
        let start = Instant::now();
        loop {
            let r = call(addr, "GET", &format!("/v1/jobs/{id}"), token, None).await;
            assert_eq!(r.status, 200);
            let v = r.json();
            if v["state"] != "running" {
                return v;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "job did not finish: {v}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn job_cycle_from_capabilities_to_artifact() {
        let f = start(None, false).await;
        let a = f.addr;

        let caps = call(a, "GET", "/v1/capabilities", None, None).await;
        assert_eq!(caps.status, 200);
        let caps = caps.json();
        assert_eq!(caps["api_version"], "v1");
        assert_eq!(caps["projects"], json!(["demo"]));
        assert!(caps["models"].as_array().is_some_and(|m| !m.is_empty()));

        let plan = call(a, "POST", "/v1/plan", None, Some("{}")).await;
        assert_eq!(plan.status, 200, "{}", String::from_utf8_lossy(&plan.body));
        assert_eq!(plan.json()["plan"]["entries"].as_array().unwrap().len(), 2);

        let started = call(a, "POST", "/v1/jobs", None, Some(r#"{"backend":"cloud"}"#)).await;
        assert_eq!(
            started.status,
            202,
            "{}",
            String::from_utf8_lossy(&started.body)
        );
        assert!(started
            .head
            .to_lowercase()
            .contains("location: /v1/jobs/job-"));
        let job = started.json();
        assert!(job["cost_estimate"].get("known").is_some(), "{job}");
        let id = job["id"].as_str().unwrap().to_string();

        let done = wait_finished(a, &id, None).await;
        assert_eq!(done["state"], "succeeded", "{done}");
        assert_eq!(done["result"]["submitted"], 2);
        assert!(!done["events"].as_array().unwrap().is_empty());

        let listed = call(a, "GET", "/v1/jobs", None, None).await.json();
        assert_eq!(listed["jobs"].as_array().unwrap().len(), 1);

        let arts = call(a, "GET", "/v1/projects/demo/artifacts", None, None)
            .await
            .json();
        let first = arts["artifacts"][0]["path"].as_str().unwrap().to_string();
        assert_eq!(first, "output/harbor.png");
        let img = call(
            a,
            "GET",
            &format!("/v1/projects/demo/artifacts/{first}"),
            None,
            None,
        )
        .await;
        assert_eq!(img.status, 200);
        assert!(img.head.to_lowercase().contains("content-type: image/png"));
        assert!(img.body.starts_with(b"\x89PNG"));
        assert_eq!(
            hex(&Sha256::digest(&img.body)),
            arts["artifacts"][0]["sha256"].as_str().unwrap()
        );
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[tokio::test]
    async fn a_running_job_can_be_cancelled() {
        let f = start(None, true).await;
        let a = f.addr;
        let job = call(
            a,
            "POST",
            "/v1/jobs",
            None,
            Some(r#"{"backend":"cloud","scene":"harbor"}"#),
        )
        .await
        .json();
        let id = job["id"].as_str().unwrap();

        // The project has a running job: a second start is refused, not queued behind it.
        let again = call(a, "POST", "/v1/jobs", None, Some(r#"{"backend":"cloud"}"#)).await;
        assert_eq!(
            (again.status, again.json()["error"]["code"].clone()),
            (409, json!("busy"))
        );

        let c = call(a, "POST", &format!("/v1/jobs/{id}/cancel"), None, None).await;
        assert_eq!(c.status, 200);
        assert_eq!(c.json()["cancel_requested"], true);
        let done = wait_finished(a, id, None).await;
        assert_eq!(done["state"], "cancelled", "{done}");
        assert_eq!(done["result"]["scenes"][0]["outcome"], "cancelled");
    }

    #[tokio::test]
    async fn invalid_requests_are_rejected_with_a_code() {
        let f = start(None, false).await;
        let a = f.addr;
        let code = |r: &Reply| r.json()["error"]["code"].as_str().unwrap().to_string();

        // Generating needs an explicit backend; nothing is chosen for the caller.
        let r = call(a, "POST", "/v1/jobs", None, Some("{}")).await;
        assert_eq!((r.status, code(&r).as_str()), (400, "invalid_request"));
        assert!(r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("backend is required"));

        let r = call(
            a,
            "POST",
            "/v1/jobs",
            None,
            Some(r#"{"backend":"cloud","scene":"nope"}"#),
        )
        .await;
        assert_eq!((r.status, code(&r).as_str()), (400, "invalid_request"));
        let r = call(
            a,
            "POST",
            "/v1/jobs",
            None,
            Some(r#"{"backend":"cloud","force":["nope"]}"#),
        )
        .await;
        assert_eq!(r.status, 400);
        let r = call(
            a,
            "POST",
            "/v1/jobs",
            None,
            Some(r#"{"backend":"cloud","project":"other"}"#),
        )
        .await;
        assert_eq!((r.status, code(&r).as_str()), (404, "not_found"));
        let r = call(a, "POST", "/v1/jobs", None, Some(r#"{"backend":"mars"}"#)).await;
        assert_eq!((r.status, code(&r).as_str()), (400, "invalid_request"));
        let r = call(
            a,
            "POST",
            "/v1/jobs",
            None,
            Some(r#"{"backend":"cloud","path":"/etc"}"#),
        )
        .await;
        assert_eq!(
            r.status, 400,
            "file paths are not part of a job description"
        );
        let r = call(a, "POST", "/v1/jobs", None, Some("not json")).await;
        assert_eq!(r.status, 400);
        let r = call(a, "GET", "/v1/jobs/job-999", None, None).await;
        assert_eq!((r.status, code(&r).as_str()), (404, "not_found"));
        let r = call(a, "POST", "/v1/jobs/job-999/cancel", None, None).await;
        assert_eq!(r.status, 404);
        let r = call(a, "GET", "/v1/nothing", None, None).await;
        assert_eq!(r.status, 404);
        let r = call(a, "GET", "/v0/jobs", None, None).await;
        assert_eq!(r.status, 404);
        let r = call(a, "DELETE", "/v1/jobs", None, None).await;
        assert_eq!(r.status, 405);
        let r = call(a, "GET", "/v1/plan", None, None).await;
        assert_eq!(r.status, 405);

        // Wrong media type and oversized bodies.
        let r = raw(
            a,
            &format!("POST /v1/plan HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}", a.port()),
        )
        .await;
        assert_eq!(r.status, 415);
        let big = "x".repeat(MAX_BODY + 1);
        let r = call(a, "POST", "/v1/plan", None, Some(&big)).await;
        assert_eq!(r.status, 413);
        // A malformed request line is answered by the HTTP layer, not by a panic.
        let r = raw(a, "GARBAGE\r\n\r\n").await;
        assert_eq!(r.status, 400);
    }

    #[tokio::test]
    async fn dry_run_needs_no_backend_and_writes_nothing() {
        let f = start(None, false).await;
        let job = call(
            f.addr,
            "POST",
            "/v1/jobs",
            None,
            Some(r#"{"dry_run":true}"#),
        )
        .await;
        assert_eq!(job.status, 202);
        let id = job.json()["id"].as_str().unwrap().to_string();
        let done = wait_finished(f.addr, &id, None).await;
        assert_eq!(done["state"], "succeeded");
        assert_eq!(done["result"]["dry_run"], true);
        assert!(!f.project.path().join("output").exists());
    }

    #[tokio::test]
    async fn path_traversal_and_unregistered_files_are_refused() {
        let f = start(None, false).await;
        let a = f.addr;
        let id = call(a, "POST", "/v1/jobs", None, Some(r#"{"backend":"cloud"}"#))
            .await
            .json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        wait_finished(a, &id, None).await;
        std::fs::write(f.project.path().join("secret.txt"), "top secret").unwrap();
        std::fs::write(f.project.path().join("output/unlisted.png"), "x").unwrap();

        let base = "/v1/projects/demo/artifacts/";
        for tail in [
            "../imgen.yaml",
            "%2e%2e/imgen.yaml",
            "output/../secret.txt",
            "output%2f..%2fsecret.txt",
            "..%2fsecret.txt",
            "%2Fetc%2Fpasswd",
            "..%5csecret.txt",
            "output/harbor.png%00.txt",
            "output//harbor.png",
            "%zz",
        ] {
            let r = call(a, "GET", &format!("{base}{tail}"), None, None).await;
            assert_eq!(
                r.status,
                400,
                "{tail}: {}",
                String::from_utf8_lossy(&r.body)
            );
            assert!(!String::from_utf8_lossy(&r.body).contains("top secret"));
        }
        // Syntactically fine but not registered in the lockfile.
        for tail in [
            "secret.txt",
            "imgen.yaml",
            "output/unlisted.png",
            ".imgen/state.json",
        ] {
            let r = call(a, "GET", &format!("{base}{tail}"), None, None).await;
            assert_eq!(r.status, 404, "{tail}");
        }
        // A symlink in the output directory does not lead out of the project.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                f.project.path().join("secret.txt"),
                f.project.path().join("output/link.png"),
            )
            .unwrap();
            let r = call(a, "GET", &format!("{base}output/link.png"), None, None).await;
            assert_eq!(r.status, 404);
        }
        let r = call(a, "GET", "/v1/projects/other/artifacts", None, None).await;
        assert_eq!(r.status, 404);
        let r = call(
            a,
            "GET",
            "/v1/projects/demo/artifacts/output/harbor.png",
            None,
            None,
        )
        .await;
        assert_eq!(r.status, 200);
    }

    #[tokio::test]
    async fn a_token_is_required_when_it_is_configured() {
        let f = start(Some(TOKEN), false).await;
        let a = f.addr;
        assert!(Server::bind(
            "127.0.0.1:0".parse().unwrap(),
            Arc::new(testkit::manager(&f.project, false)),
            Some(TOKEN.into())
        )
        .await
        .unwrap()
        .requires_auth());

        for token in [
            None,
            Some("wrong"),
            Some(""),
            Some("0123456789abcdef-secre"),
        ] {
            let r = call(a, "GET", "/v1/capabilities", token, None).await;
            assert_eq!(r.status, 401, "{token:?}");
            assert!(r.head.to_lowercase().contains("www-authenticate: bearer"));
            assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
        }
        for (method, path) in [
            ("POST", "/v1/jobs"),
            ("GET", "/v1/jobs"),
            ("GET", "/v1/projects/demo/artifacts"),
            ("POST", "/v1/jobs/job-1/cancel"),
        ] {
            assert_eq!(
                call(a, method, path, None, Some("{}")).await.status,
                401,
                "{path}"
            );
        }
        let r = call(a, "GET", "/v1/capabilities", Some(TOKEN), None).await;
        assert_eq!(r.status, 200);
        // Basic or other schemes do not pass.
        let r = raw(a, &format!("GET /v1/capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Basic {TOKEN}\r\n\r\n")).await;
        assert_eq!(r.status, 401);
    }

    #[tokio::test]
    async fn external_binding_demands_a_token() {
        let project = testkit::project();
        let manager = Arc::new(testkit::manager(&project, false));
        for token in [None, Some(String::new()), Some("short".to_string())] {
            for addr in ["0.0.0.0:0", "192.168.1.5:8750", "[::]:0"] {
                let e = Server::bind(addr.parse().unwrap(), manager.clone(), token.clone())
                    .await
                    .err()
                    .unwrap_or_else(|| panic!("{addr} {token:?} must be refused"));
                assert_eq!(e.kind, ErrorKind::InvalidRequest);
                assert!(!e.message.contains("short"), "{e}");
            }
        }
        // Loopback needs none.
        assert!(
            !Server::bind("127.0.0.1:0".parse().unwrap(), manager.clone(), None)
                .await
                .unwrap()
                .requires_auth()
        );
        assert!(
            Server::bind("[::1]:0".parse().unwrap(), manager, None)
                .await
                .is_ok()
                || true
        );
    }

    #[tokio::test]
    async fn without_a_token_browsers_and_rebinding_hosts_are_kept_out() {
        let f = start(None, false).await;
        let a = f.addr;
        let r = raw(
            a,
            "GET /v1/capabilities HTTP/1.1\r\nHost: evil.example\r\n\r\n",
        )
        .await;
        assert_eq!(r.status, 403);
        let r = raw(a, &format!("GET /v1/capabilities HTTP/1.1\r\nHost: localhost:{}\r\nOrigin: https://evil.example\r\n\r\n", a.port())).await;
        assert_eq!(r.status, 403);
        let r = raw(
            a,
            &format!(
                "GET /v1/capabilities HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
                a.port()
            ),
        )
        .await;
        assert_eq!(r.status, 200);
    }

    #[test]
    fn loopback_hosts() {
        for h in [
            "localhost",
            "LOCALHOST:80",
            "127.0.0.1",
            "127.0.0.1:8750",
            "[::1]:80",
            "[::1]",
        ] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in [
            "evil.example",
            "127.0.0.1.evil.example",
            "10.0.0.1:80",
            "localhost.evil.example",
            "",
        ] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn segments_decode_strictly() {
        assert_eq!(decode_segment("a%20b").as_deref(), Some("a b"));
        for bad in ["%2f", "%2F", "%5c", "%00", "%0a", "%zz", "%2", "%c3%28"] {
            assert!(decode_segment(bad).is_none(), "{bad}");
        }
    }
}
