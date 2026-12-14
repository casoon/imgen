//! Worker protocol, version 1: one JSON object per line. The host writes requests to the worker's
//! stdin, the worker answers on stdout, logs go to stderr. Every request carries an `id` that the
//! answer repeats. See `docs/reference/worker-protocol.md`.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// A request. `v` is the protocol version of the sender.
#[derive(Debug, Serialize)]
pub struct Request<'a> {
    pub v: u32,
    pub id: u64,
    #[serde(flatten)]
    pub op: Op<'a>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op<'a> {
    /// First message after start: protocol, worker and engine versions.
    Handshake,
    /// State of the worker: loaded model, how often weights were loaded.
    Health,
    /// Load model weights. Sent only when the worker holds no model yet.
    LoadModel {
        model: &'a str,
        revision: &'a str,
        /// Directory of the installed model, if the model store has one.
        path: Option<&'a str>,
        /// Engine-specific parameters from the catalog; opaque to the host.
        params: Option<&'a serde_json::Value>,
    },
    Generate {
        job_id: &'a str,
        prompt: &'a str,
        width: u32,
        height: u32,
        seed: Option<u64>,
        steps: Option<u32>,
        /// Reference images, in order.
        references: &'a [String],
        /// Project-relative path the worker writes the PNG to.
        output: &'a str,
    },
    /// Finish: free the model and exit with status 0.
    Shutdown,
}

/// An answer: `ok` with `result`, or not `ok` with `error`.
#[derive(Debug, Deserialize)]
pub struct Response {
    pub v: u32,
    pub id: Option<u64>,
    pub ok: bool,
    #[serde(default)]
    pub result: serde_json::Value,
    #[serde(default)]
    pub error: Option<ErrorBody>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct HandshakeInfo {
    pub protocol: u32,
    pub worker_version: String,
    pub pid: u32,
    /// `mflux`, `diffusers` or `fake` (tests).
    pub engine: String,
    /// Installed engine package version; `None` when the engine is not installed.
    #[serde(default)]
    pub engine_version: Option<String>,
    /// License string from the engine package metadata, as reported (not interpreted).
    #[serde(default)]
    pub engine_license: Option<String>,
    pub engine_available: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct HealthInfo {
    pub model: Option<String>,
    /// How often weights were loaded since the worker started.
    pub load_count: u64,
    pub jobs_done: u64,
    #[serde(default)]
    pub peak_rss_bytes: Option<u64>,
    /// Peak GPU memory allocated by the engine (`torch.cuda.max_memory_allocated()`); only
    /// engines that run on a CUDA device report it.
    #[serde(default)]
    pub peak_vram_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct LoadInfo {
    pub load_seconds: f64,
    #[serde(default)]
    pub peak_rss_bytes: Option<u64>,
    #[serde(default)]
    pub peak_vram_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct GenerateInfo {
    pub output: String,
    pub width: u32,
    pub height: u32,
    pub run_seconds: f64,
    #[serde(default)]
    pub peak_rss_bytes: Option<u64>,
    #[serde(default)]
    pub peak_vram_bytes: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_one_flat_json_line() {
        let refs = vec!["refs/a.png".to_string()];
        let req = Request {
            v: PROTOCOL_VERSION,
            id: 7,
            op: Op::Generate {
                job_id: "j1",
                prompt: "a \"fox\"\nin snow",
                width: 1024,
                height: 576,
                seed: Some(1),
                steps: None,
                references: &refs,
                output: ".imgen/worker/j1.png",
            },
        };
        let line = serde_json::to_string(&req).unwrap();
        assert!(!line.contains('\n'));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["op"], "generate");
        assert_eq!(v["v"], 1);
        assert_eq!(v["id"], 7);
        assert_eq!(v["prompt"], "a \"fox\"\nin snow");
        assert_eq!(v["seed"], 1);
        assert!(v["steps"].is_null());
    }

    #[test]
    fn peak_vram_is_optional_in_every_result() {
        let old: GenerateInfo = serde_json::from_str(
            r#"{"output":"o.png","width":1,"height":1,"run_seconds":0.5,"peak_rss_bytes":7}"#,
        )
        .unwrap();
        assert_eq!(old.peak_vram_bytes, None);
        let new: GenerateInfo = serde_json::from_str(
            r#"{"output":"o.png","width":1,"height":1,"run_seconds":0.5,"peak_vram_bytes":9}"#,
        )
        .unwrap();
        assert_eq!((new.peak_rss_bytes, new.peak_vram_bytes), (None, Some(9)));
        let h: HealthInfo = serde_json::from_str(
            r#"{"model":null,"load_count":0,"jobs_done":0,"peak_vram_bytes":3}"#,
        )
        .unwrap();
        assert_eq!(h.peak_vram_bytes, Some(3));
        let l: LoadInfo = serde_json::from_str(r#"{"load_seconds":1.0}"#).unwrap();
        assert_eq!(l.peak_vram_bytes, None);
    }

    #[test]
    fn error_response_parses() {
        let r: Response = serde_json::from_str(
            r#"{"v":1,"id":3,"ok":false,"error":{"code":"out_of_memory","message":"no"}}"#,
        )
        .unwrap();
        assert!(!r.ok);
        assert_eq!(r.error.unwrap().code, "out_of_memory");
    }
}
