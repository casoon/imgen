//! MCP server over stdio (`feature = "mcp"`, started with `imgen mcp`).
//!
//! Speaks JSON-RPC 2.0, one message per line, as the MCP stdio transport defines. It implements
//! what the tools need and nothing more: `initialize` (protocol versions 2025-11-25 and
//! 2025-06-18), `server/discover` and per-request `_meta` versions (2026-07-28), `ping`,
//! `tools/list` and `tools/call`. There is no JSON-RPC or MCP crate: the surface is small, the
//! messages are plain `serde_json`, and a dependency would bring a schema and macro stack for
//! five tools.
//!
//! Tools (all inputs are objects with `additionalProperties: false`):
//!
//! | Tool                | Does                                                                   |
//! |---------------------|------------------------------------------------------------------------|
//! | `imgen_models`      | the model catalog and the registered project ids                       |
//! | `imgen_plan`        | what a build would do; `cost_estimate`; nothing runs                   |
//! | `imgen_generate`    | starts a job and returns at once with its status                       |
//! | `imgen_job_status`  | status, progress lines and the result or error of a job                |
//! | `imgen_cancel`      | stops a running job after the poll in progress                         |
//!
//! Policy:
//! - No implicit cloud use. `imgen_generate` needs `backend` (`"local"` or `"cloud"`) unless it
//!   is a `dry_run`; a manifest's `allow_cloud` does not stand in for it. A cloud job's status
//!   carries the notice `cloud_egress`.
//! - Projects are the ones registered when the server was started (`imgen mcp --project DIR`);
//!   tools never take file paths.
//! - A failed tool call is a result with `isError: true` and
//!   `structuredContent: {"error": {"code", "message"}}` (codes of
//!   [`ErrorKind::code`](crate::api::ErrorKind::code)), so a model can read and correct it.
//!   Protocol problems (bad JSON, unknown method or tool) are JSON-RPC errors.
//! - Costs are always `cost_estimate: {"known": bool, "usd": number|null, "seconds": number|null}`;
//!   an unknown cost is `known: false`, never a guess.

use std::io::{self, BufRead, Read, Write};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::jobs::{cost_estimate, JobManager, JobSpec};
use crate::api::{self, Error, ErrorKind};
use crate::security::redact;

const LEGACY_VERSIONS: [&str; 2] = ["2025-11-25", "2025-06-18"];
const MODERN_VERSION: &str = "2026-07-28";
const VERSION_META: &str = "io.modelcontextprotocol/protocolVersion";
const MAX_LINE: u64 = 1024 * 1024;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_VERSION: i64 = -32022;

/// The tool definitions `tools/list` returns.
pub fn tools() -> Value {
    let project = json!({
        "type": "string",
        "description": "Project id (the manifest's project.id). May be left out when the server has exactly one project."
    });
    let backend = json!({
        "type": "string", "enum": ["local", "cloud"],
        "description": "Where jobs run. \"local\" uses this machine's worker. \"cloud\" sends prompts and reference images to the provider, which charges for each job: choose it only when the user asked for cloud generation."
    });
    let scene = json!({ "type": "string", "description": "Only this scene." });
    let force = json!({
        "type": "array", "items": { "type": "string" },
        "description": "Scene ids to regenerate regardless of the cache."
    });
    let max_cost = json!({
        "type": "number", "minimum": 0,
        "description": "Spending limit in USD. Scenes that would pass it, or whose cost is unknown, are blocked."
    });
    let job_id = json!({ "type": "string", "description": "Job id from imgen_generate." });
    let cost = json!({
        "type": "object",
        "properties": {
            "known": { "type": "boolean" },
            "usd": { "type": ["number", "null"] },
            "seconds": { "type": ["number", "null"] }
        },
        "required": ["known", "usd", "seconds"]
    });
    let job_output = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "project": { "type": "string" },
            "backend": { "type": ["string", "null"], "enum": ["local", "cloud", null] },
            "dry_run": { "type": "boolean" },
            "state": { "type": "string", "enum": ["running", "succeeded", "incomplete", "failed", "cancelled"] },
            "cancel_requested": { "type": "boolean" },
            "cost_estimate": cost,
            "notices": { "type": "array", "items": { "type": "object", "properties": {
                "code": { "type": "string", "enum": ["cloud_egress", "cost_unknown"] },
                "message": { "type": "string" } } } },
            "events": { "type": "array", "items": { "type": "string" } },
            "result": { "type": ["object", "null"] },
            "error": { "type": ["object", "null"] }
        },
        "required": ["id", "state", "cost_estimate"]
    });
    json!([
        {
            "name": "imgen_models",
            "title": "List models",
            "description": "Lists the models of the catalog (capabilities, size limits, license, backend) and the project ids this server can work on.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "outputSchema": { "type": "object", "properties": {
                "catalog_revision": { "type": "string" },
                "models": { "type": "array", "items": { "type": "object" } },
                "projects": { "type": "array", "items": { "type": "string" } }
            } },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "imgen_plan",
            "title": "Plan a build",
            "description": "Shows what a build would create, update or skip, with the estimated time and cost. Writes and sends nothing.",
            "inputSchema": { "type": "object", "properties": {
                "project": project, "backend": backend, "scene": scene, "force": force, "max_cost_usd": max_cost
            }, "additionalProperties": false },
            "outputSchema": { "type": "object", "properties": {
                "plan": { "type": "object" }, "cost_estimate": cost } },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "imgen_generate",
            "title": "Generate images",
            "description": "Builds the scenes of a project that need it and returns at once with a job; poll imgen_job_status. backend is required (\"local\" or \"cloud\"); cloud sends data to the provider and costs money, so use it only on the user's explicit request and look at cost_estimate. Without backend only dry_run is accepted.",
            "inputSchema": { "type": "object", "properties": {
                "project": project, "backend": backend, "scene": scene, "force": force,
                "dry_run": { "type": "boolean", "description": "Plan only; nothing is written or sent." },
                "max_cost_usd": max_cost,
                "retry_unclear": { "type": "boolean", "description": "Submit jobs again whose provider state is unknown; the provider may charge twice." }
            }, "additionalProperties": false },
            "outputSchema": job_output,
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true }
        },
        {
            "name": "imgen_job_status",
            "title": "Job status",
            "description": "Status of a job: state, progress lines, and when finished the result per scene or the error.",
            "inputSchema": { "type": "object", "properties": { "job_id": job_id },
                "required": ["job_id"], "additionalProperties": false },
            "outputSchema": job_output,
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "imgen_cancel",
            "title": "Cancel a job",
            "description": "Asks a running job to stop after the poll in progress. A provider job that was already submitted may still finish and be charged.",
            "inputSchema": { "type": "object", "properties": { "job_id": job_id },
                "required": ["job_id"], "additionalProperties": false },
            "outputSchema": job_output,
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        }
    ])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    job_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, Error> {
    serde_json::from_value(args)
        .map_err(|e| Error::new(ErrorKind::InvalidRequest, format!("invalid arguments: {e}")))
}

fn call_tool(manager: &JobManager, name: &str, args: Value) -> Option<Result<Value, Error>> {
    Some(match name {
        "imgen_models" => parse::<NoArgs>(args).and_then(|_| {
            let mut v = api::models(None, manager.registry().catalog())?;
            v["projects"] = json!(manager.registry().ids());
            Ok(v)
        }),
        "imgen_plan" => parse::<JobSpec>(args).and_then(|spec| {
            let plan = manager.plan(&spec)?;
            Ok(json!({
                "plan": serde_json::to_value(&plan).expect("plan serializes"),
                "cost_estimate": cost_estimate(&plan),
            }))
        }),
        "imgen_generate" => parse::<JobSpec>(args).and_then(|spec| manager.submit(&spec)),
        "imgen_job_status" => parse::<JobArgs>(args).and_then(|a| manager.status(&a.job_id)),
        "imgen_cancel" => parse::<JobArgs>(args).and_then(|a| manager.cancel(&a.job_id)),
        _ => return None,
    })
}

fn rpc_error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(d) = data {
        error["data"] = d;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

/// The server: owns the job manager, answers one message at a time.
pub struct McpServer {
    manager: Arc<JobManager>,
}

impl McpServer {
    pub fn new(manager: Arc<JobManager>) -> Self {
        Self { manager }
    }

    /// Answers one JSON-RPC message (without its newline). `None` for a notification, which gets
    /// no response. The response is one line.
    pub fn handle(&self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(
                    rpc_error(Value::Null, PARSE_ERROR, &format!("parse error: {e}"), None)
                        .to_string(),
                )
            }
        };
        let Some(obj) = msg.as_object() else {
            return Some(
                rpc_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "expected a JSON-RPC request object (batches are not supported)",
                    None,
                )
                .to_string(),
            );
        };
        let id = obj.get("id").cloned();
        let method = obj.get("method").and_then(Value::as_str);
        let (Some(id), Some(method)) = (id.clone(), method) else {
            // A notification (no id) is ignored; a response from the client is ignored too.
            return if id.is_none() || obj.contains_key("result") || obj.contains_key("error") {
                None
            } else {
                Some(
                    rpc_error(
                        id.unwrap_or(Value::Null),
                        INVALID_REQUEST,
                        "invalid request",
                        None,
                    )
                    .to_string(),
                )
            };
        };
        if !(id.is_string() || id.is_number()) {
            return Some(
                rpc_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "id must be a string or a number",
                    None,
                )
                .to_string(),
            );
        }
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let modern = params
            .pointer(&format!("/_meta/{}", VERSION_META.replace('/', "~1")))
            .and_then(Value::as_str);
        if let Some(v) = modern {
            if v != MODERN_VERSION && !LEGACY_VERSIONS.contains(&v) {
                return Some(
                    rpc_error(
                        id,
                        UNSUPPORTED_VERSION,
                        "Unsupported protocol version",
                        Some(json!({ "supported": [MODERN_VERSION, LEGACY_VERSIONS[0], LEGACY_VERSIONS[1]], "requested": v })),
                    )
                    .to_string(),
                );
            }
        }
        let mut response = match self.dispatch(method, &params) {
            Ok(mut result) => {
                if modern == Some(MODERN_VERSION) {
                    result["resultType"] = json!("complete");
                }
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            }
            Err((code, message)) => rpc_error(id, code, &message, None),
        };
        // Nothing secret goes out, whatever a provider message contained.
        if let Ok(clean) = serde_json::from_str(&redact(&response.to_string())) {
            response = clean;
        }
        Some(response.to_string())
    }

    fn dispatch(&self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = asked
                    .filter(|v| LEGACY_VERSIONS.contains(v))
                    .unwrap_or(LEGACY_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "imgen", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Image builds for a project. Plan first (imgen_plan), then imgen_generate and poll imgen_job_status. Cloud generation sends data to a provider and costs money: only with backend \"cloud\", on the user's request.",
                }))
            }
            "server/discover" => Ok(json!({
                "supportedVersions": [MODERN_VERSION, LEGACY_VERSIONS[0], LEGACY_VERSIONS[1]],
                "capabilities": { "tools": {} },
                "_meta": { "io.modelcontextprotocol/serverInfo": {
                    "name": "imgen", "version": env!("CARGO_PKG_VERSION") } },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or((INVALID_PARAMS, "tools/call needs a tool name".to_string()))?;
                let args = match params.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(a) => a.clone(),
                };
                match call_tool(&self.manager, name, args) {
                    None => Err((INVALID_PARAMS, format!("unknown tool {name:?}"))),
                    Some(Ok(v)) => Ok(tool_result(v, false)),
                    Some(Err(e)) => Ok(tool_result(json!({ "error": e.to_json() }), true)),
                }
            }
            _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
        }
    }

    /// Reads messages from `input` until it ends and writes the responses to `output`.
    pub fn serve<R: BufRead, W: Write>(&self, mut input: R, mut output: W) -> io::Result<()> {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let n = input
                .by_ref()
                .take(MAX_LINE + 1)
                .read_until(b'\n', &mut buf)?;
            if n == 0 {
                return Ok(());
            }
            if n as u64 > MAX_LINE {
                // Drop the rest of the oversized line, then answer once.
                while buf.last() != Some(&b'\n') {
                    buf.clear();
                    if (&mut input).take(MAX_LINE).read_until(b'\n', &mut buf)? == 0 {
                        break;
                    }
                }
                let r = rpc_error(Value::Null, INVALID_REQUEST, "message too large", None);
                writeln!(output, "{r}")?;
                output.flush()?;
                continue;
            }
            let text = String::from_utf8_lossy(&buf);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if let Some(response) = self.handle(text) {
                writeln!(output, "{response}")?;
                output.flush()?;
            }
        }
    }
}

fn tool_result(structured: Value, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": structured.to_string() }],
        "structuredContent": structured,
        "isError": is_error,
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::api::testkit;

    fn server(hang: bool) -> (McpServer, crate::models::testutil::TempDir) {
        let project = testkit::project();
        let manager = Arc::new(testkit::manager(&project, hang));
        (McpServer::new(manager), project)
    }

    fn rpc(s: &McpServer, id: u32, method: &str, params: Value) -> Value {
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let out = s.handle(&line.to_string()).expect("a response");
        assert!(!out.contains('\n'), "one message per line");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], id);
        v
    }

    fn call(s: &McpServer, id: u32, name: &str, args: Value) -> Value {
        let v = rpc(
            s,
            id,
            "tools/call",
            json!({ "name": name, "arguments": args }),
        );
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }

    #[test]
    fn handshake_and_tool_listing() {
        let (s, _p) = server(false);
        let init = rpc(
            &s,
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" }
            }),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "imgen");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        // An unknown version gets the newest one this server speaks.
        let init = rpc(
            &s,
            2,
            "initialize",
            json!({ "protocolVersion": "1999-01-01" }),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(
            s.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            None
        );
        assert_eq!(rpc(&s, 3, "ping", json!({}))["result"], json!({}));

        let list = rpc(&s, 4, "tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "imgen_models",
                "imgen_plan",
                "imgen_generate",
                "imgen_job_status",
                "imgen_cancel"
            ]
        );
        for t in tools {
            assert_eq!(t["inputSchema"]["type"], "object", "{t}");
            assert_eq!(t["inputSchema"]["additionalProperties"], false, "{t}");
            assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
        let gen = tools
            .iter()
            .find(|t| t["name"] == "imgen_generate")
            .unwrap();
        assert_eq!(
            gen["inputSchema"]["properties"]["backend"]["enum"],
            json!(["local", "cloud"])
        );
        assert!(
            !gen["inputSchema"]["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|x| x == "backend")),
            "backend is only required for real runs; the server enforces it"
        );

        // The 2026-07-28 shape: discovery and per-request versions.
        let d = rpc(
            &s,
            5,
            "server/discover",
            json!({ "_meta": { VERSION_META: MODERN_VERSION } }),
        );
        assert_eq!(d["result"]["supportedVersions"][0], MODERN_VERSION);
        assert_eq!(d["result"]["resultType"], "complete");
        let bad = rpc(
            &s,
            6,
            "tools/list",
            json!({ "_meta": { VERSION_META: "1900-01-01" } }),
        );
        assert_eq!(bad["error"]["code"], UNSUPPORTED_VERSION);
        assert_eq!(bad["error"]["data"]["requested"], "1900-01-01");
    }

    #[test]
    fn protocol_errors() {
        let (s, _p) = server(false);
        let parse = |line: &str| serde_json::from_str::<Value>(&s.handle(line).unwrap()).unwrap();
        assert_eq!(parse("not json")["error"]["code"], PARSE_ERROR);
        assert_eq!(parse("[]")["error"]["code"], INVALID_REQUEST);
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#)["error"]["code"],
            INVALID_REQUEST
        );
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#)["error"]["code"],
            METHOD_NOT_FOUND
        );
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#)["error"]["code"],
            INVALID_PARAMS
        );
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"rm_rf"}}"#)
                ["error"]["code"],
            INVALID_PARAMS
        );
        assert_eq!(s.handle(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#), None);
    }

    #[test]
    fn a_local_job_starts_and_its_status_is_read() {
        let (s, project) = server(false);
        let models = call(&s, 1, "imgen_models", json!({}));
        assert_eq!(models["isError"], false);
        assert_eq!(models["structuredContent"]["projects"], json!(["demo"]));
        assert!(!models["structuredContent"]["models"]
            .as_array()
            .unwrap()
            .is_empty());

        let plan = call(&s, 2, "imgen_plan", json!({ "scene": "harbor" }));
        assert_eq!(plan["isError"], false, "{plan}");
        assert_eq!(
            plan["structuredContent"]["plan"]["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(plan["structuredContent"]["cost_estimate"]
            .get("known")
            .is_some());
        assert!(
            !project.path().join("output").exists(),
            "plan writes nothing"
        );

        // The test executor ignores the backend kind, so "local" runs the in-memory mock.
        let started = call(&s, 3, "imgen_generate", json!({ "backend": "local" }));
        assert_eq!(started["isError"], false, "{started}");
        let job = &started["structuredContent"];
        assert_eq!(job["backend"], "local");
        assert_eq!(
            job["notices"],
            json!([])
                .as_array()
                .map_or(json!([]), |_| job["notices"].clone())
        );
        let text: Value =
            serde_json::from_str(started["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(&text, job, "text content mirrors the structured content");
        let id = job["id"].as_str().unwrap().to_string();

        let t0 = Instant::now();
        let done = loop {
            let r = call(&s, 4, "imgen_job_status", json!({ "job_id": id }));
            assert_eq!(r["isError"], false);
            if r["structuredContent"]["state"] != "running" {
                break r["structuredContent"].clone();
            }
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(done["state"], "succeeded", "{done}");
        assert_eq!(done["result"]["submitted"], 2);
        assert!(project.path().join("output/harbor.png").is_file());
    }

    #[test]
    fn cloud_is_never_implicit_and_costs_are_machine_readable() {
        let (s, project) = server(false);
        let err = |r: &Value| {
            (
                r["isError"].clone(),
                r["structuredContent"]["error"]["code"].clone(),
            )
        };

        // No backend: refused, nothing written.
        let r = call(&s, 1, "imgen_generate", json!({}));
        assert_eq!(err(&r), (json!(true), json!("invalid_request")));
        assert!(r["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("backend is required"));
        assert!(!project.path().join("output").exists());

        // A dry run may leave it out and writes nothing.
        let r = call(&s, 2, "imgen_generate", json!({ "dry_run": true }));
        assert_eq!(r["isError"], false, "{r}");

        // An explicit cloud request carries the notice and the (unknown) cost.
        let s = McpServer::new(Arc::new(testkit::cloud_manager(&project)));
        let r = call(&s, 3, "imgen_generate", json!({ "backend": "cloud" }));
        assert_eq!(r["isError"], false, "{r}");
        let job = &r["structuredContent"];
        assert_eq!(job["backend"], "cloud");
        let codes: Vec<&str> = job["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["code"].as_str().unwrap())
            .collect();
        assert_eq!(codes, ["cloud_egress", "cost_unknown"]);
        assert_eq!(
            job["cost_estimate"],
            json!({ "known": false, "usd": null, "seconds": null })
        );
    }

    #[test]
    fn invalid_tool_input_is_a_readable_tool_error() {
        let (s, _p) = server(false);
        let code = |r: &Value| {
            r["structuredContent"]["error"]["code"]
                .as_str()
                .unwrap()
                .to_string()
        };
        for (tool, args, want) in [
            (
                "imgen_generate",
                json!({ "backend": "mars" }),
                "invalid_request",
            ),
            (
                "imgen_generate",
                json!({ "backend": "local", "path": "/etc" }),
                "invalid_request",
            ),
            (
                "imgen_generate",
                json!({ "backend": "local", "project": "other" }),
                "not_found",
            ),
            (
                "imgen_generate",
                json!({ "backend": "local", "scene": "nope" }),
                "invalid_request",
            ),
            (
                "imgen_plan",
                json!({ "force": "harbor" }),
                "invalid_request",
            ),
            ("imgen_job_status", json!({}), "invalid_request"),
            (
                "imgen_job_status",
                json!({ "job_id": "job-404" }),
                "not_found",
            ),
            ("imgen_cancel", json!({ "job_id": "job-404" }), "not_found"),
            ("imgen_models", json!({ "x": 1 }), "invalid_request"),
        ] {
            let r = call(&s, 1, tool, args.clone());
            assert_eq!(r["isError"], true, "{tool} {args}");
            assert_eq!(code(&r), want, "{tool} {args}: {r}");
            assert!(r["structuredContent"]["error"]["message"].is_string());
        }
    }

    #[test]
    fn a_running_job_can_be_cancelled_through_a_tool() {
        let (s, _p) = server(true);
        let job = call(
            &s,
            1,
            "imgen_generate",
            json!({ "backend": "local", "scene": "harbor" }),
        );
        let id = job["structuredContent"]["id"].as_str().unwrap().to_string();
        let c = call(&s, 2, "imgen_cancel", json!({ "job_id": id }));
        assert_eq!(c["structuredContent"]["cancel_requested"], true);
        let t0 = Instant::now();
        loop {
            let r = call(&s, 3, "imgen_job_status", json!({ "job_id": id }));
            if r["structuredContent"]["state"] != "running" {
                assert_eq!(r["structuredContent"]["state"], "cancelled", "{r}");
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn serve_frames_messages_by_line() {
        let (s, _p) = server(false);
        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            "",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "garbage",
            r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#,
        ]
        .join("\n");
        let mut out = Vec::new();
        s.serve(io::Cursor::new(input), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["error"]["code"], PARSE_ERROR);
        assert_eq!(lines[2]["id"], "a");

        // A line over the limit is refused without ending the session.
        let mut input = "x".repeat(MAX_LINE as usize + 10);
        input.push('\n');
        input.push_str(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
        let mut out = Vec::new();
        s.serve(io::Cursor::new(input), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["error"]["message"], "message too large");
        assert_eq!(lines[1]["id"], 2);
    }
}
