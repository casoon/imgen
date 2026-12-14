//! API-003 AK-01: an MCP client starts a local job and reads its status over the real stdio
//! transport. The job runs through the local backend with the fake engine of the shipped
//! worker (needs `python3`; the test says so and passes without it, like the other worker tests).
#![cfg(feature = "mcp")]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Dirs {
    root: PathBuf,
}

impl Dirs {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("imgen-mcp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("project")).unwrap();
        std::fs::create_dir_all(root.join("store/fixture__local-text/r1")).unwrap();
        Self { root }
    }
}

impl Drop for Dirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Client {
    fn start(d: &Dirs, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_imgen"))
            .arg("mcp")
            .args(["--project", d.root.join("project").to_str().unwrap()])
            .args([
                "--catalog",
                d.root.join("project/imgen.catalog.json").to_str().unwrap(),
            ])
            .args([
                "--worker",
                concat!(env!("CARGO_MANIFEST_DIR"), "/worker/imgen_worker.py"),
            ])
            .args([
                "--engine",
                "fake",
                "--memory-profile",
                "unified16",
                "--hardware",
                "test-hw",
            ])
            .args(["--models-dir", d.root.join("store").to_str().unwrap()])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("imgen starts");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("a response line");
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
        assert_eq!(v["id"], id);
        v
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let v = self.request("tools/call", json!({ "name": name, "arguments": args }));
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

fn write_project(d: &Dirs) {
    let p = d.root.join("project");
    std::fs::write(
        p.join("imgen.yaml"),
        "schema_version: 1\nproject: { id: demo, default_profile: p }\n\
         profiles:\n  - { id: p, model: fixture/local-text, width: 512, height: 288 }\n\
         scenes:\n  - { id: a, prompt: A harbor }\n\
         outputs:\n  - { id: o, dir: output, format: png }\n",
    )
    .unwrap();
    std::fs::write(
        p.join("imgen.catalog.json"),
        format!(
            r#"{{"schema_version":1,"catalog_revision":"t","models":[{{"id":"fixture/local-text","revision":"r1",
            "backend":"local-worker","capabilities":{{"max_references":0}},"limits":{{"min_side":64,"max_side":8192}},
            "license":{{"spdx":"LicenseRef-fixture"}},"source":{{"url":"https://example.invalid/m"}},
            "files":[{{"path":"w","sha256":"{}","size":1073741824}}],"fixture":true}}]}}"#,
            "0".repeat(64)
        ),
    )
    .unwrap();
    std::fs::write(
        d.root
            .join("store/fixture__local-text/r1/.imgen-model.json"),
        r#"{"managed_by":"imgen","id":"fixture/local-text","revision":"r1"}"#,
    )
    .unwrap();
}

fn have_python() -> bool {
    Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn client_starts_a_local_job_and_reads_its_status() {
    if !have_python() {
        eprintln!("SKIPPED: python3 not available (the fake worker needs it)");
        return;
    }
    let d = Dirs::new();
    write_project(&d);
    let mut c = Client::start(&d, &[]);

    let init = c.request(
        "initialize",
        json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "imgen");
    let tools = c.request("tools/list", json!({}));
    assert!(tools["result"]["tools"].as_array().unwrap().len() >= 5);

    let started = c.tool("imgen_generate", json!({ "backend": "local" }));
    assert_eq!(started["isError"], false, "{started}");
    let id = started["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t0 = Instant::now();
    let done = loop {
        let s = c.tool("imgen_job_status", json!({ "job_id": id }));
        if s["structuredContent"]["state"] != "running" {
            break s["structuredContent"].clone();
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "{s}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["result"]["submitted"], 1);
    assert!(Path::new(&d.root.join("project/output/a.png")).is_file());

    // Without an explicit backend nothing starts.
    let again = c.tool("imgen_generate", json!({}));
    assert_eq!(
        again["structuredContent"]["error"]["code"],
        "invalid_request"
    );
}
