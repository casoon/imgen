//! Segmind adapter: asynchronous v2 requests against api.segmind.com.
//!
//! `JobHandle::poll_hint` holds `"{status_url}\n{response_url}"` (either part may be empty);
//! empty or missing parts fall back to `/v2/requests/{id}/status` and `/v2/requests/{id}`.

use std::fmt;

use reqwest::Client;
use serde_json::{json, Value};

use super::higgsfield::ensure_png;
use super::replicate::{best_aspect_ratio, send_with_retry};
use super::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
};

const API_BASE: &str = "https://api.segmind.com/v2";

/// Model a Segmind job uses when neither the job nor `--model` names one.
pub const DEFAULT_MODEL: &str = "flux-1.1-pro";

// ---------------------------------------------------------------------------
// Static model table; unknown slugs get a generic body
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Flux11Pro,
    FluxSchnell,
    Generic,
}

fn kind_of(model: &str) -> Kind {
    match model {
        "flux-1.1-pro" => Kind::Flux11Pro,
        "flux-schnell" => Kind::FluxSchnell,
        _ => Kind::Generic,
    }
}

const FLUX_PRO_RATIOS: &[&str] = &[
    "custom", "1:1", "16:9", "2:3", "3:2", "4:5", "5:4", "9:16", "3:4", "4:3",
];

fn check_range(label: &str, value: u32, min: u32, max: u32) -> Result<(), BackendError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(BackendError::ModelUnavailable(format!(
            "{label} {value} is outside the range {min}-{max} this Segmind model accepts"
        )))
    }
}

/// Nearest multiple of 16.
fn round16(v: u32) -> u32 {
    (v + 8) / 16 * 16
}

/// JSON body of a submit request for `req`. Pure; no credentials involved.
fn build_body(req: &GenerationRequest) -> Result<Value, BackendError> {
    let mut body = json!({"prompt": req.prompt});
    let map = body.as_object_mut().expect("object literal");
    match kind_of(&req.model) {
        Kind::Flux11Pro => {
            check_range("Width", req.width, 256, 1440)?;
            check_range("Height", req.height, 256, 1440)?;
            let allowed: Vec<String> = FLUX_PRO_RATIOS.iter().map(|r| r.to_string()).collect();
            let ratio = best_aspect_ratio(req.width, req.height, &allowed);
            map.insert("aspect_ratio".into(), json!(ratio));
            if ratio == "custom" {
                map.insert("width".into(), json!(round16(req.width)));
                map.insert("height".into(), json!(round16(req.height)));
            }
            map.insert("output_format".into(), json!("png"));
            map.insert("safety_tolerance".into(), json!(2));
        }
        Kind::FluxSchnell => {
            check_range("Width", req.width, 128, 2048)?;
            check_range("Height", req.height, 128, 2048)?;
            map.insert("width".into(), json!(req.width));
            map.insert("height".into(), json!(req.height));
            if let Some(steps) = req.steps {
                check_range("Steps", steps, 1, 8)?;
                map.insert("steps".into(), json!(steps));
            }
        }
        Kind::Generic => {
            map.insert("width".into(), json!(req.width));
            map.insert("height".into(), json!(req.height));
        }
    }
    if let Some(seed) = req.seed {
        map.insert("seed".into(), json!(seed));
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// Pure helpers: poll hint, status, result, errors
// ---------------------------------------------------------------------------

fn encode_hint(v: &Value) -> Option<String> {
    let get = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
    let status = if get("status_url").is_empty() {
        get("poll_url")
    } else {
        get("status_url")
    };
    let response = get("response_url");
    if status.is_empty() && response.is_empty() {
        None
    } else {
        Some(format!("{status}\n{response}"))
    }
}

/// `(status_url, response_url)` of a job, with the documented fallbacks.
fn job_urls(handle: &JobHandle) -> (String, String) {
    let (s, r) = handle
        .poll_hint
        .as_deref()
        .and_then(|h| h.split_once('\n'))
        .unwrap_or(("", ""));
    let or = |u: &str, fallback: String| {
        if u.is_empty() {
            fallback
        } else {
            u.to_string()
        }
    };
    (
        or(s, format!("{API_BASE}/requests/{}/status", handle.id)),
        or(r, format!("{API_BASE}/requests/{}", handle.id)),
    )
}

/// Where a job is; `Completed` still needs the result fetched.
#[derive(Debug, PartialEq)]
enum Stage {
    Pending(JobStatus),
    Completed,
    Failed(String),
}

fn parse_status(v: &Value) -> Result<Stage, BackendError> {
    let status = v.get("status").and_then(Value::as_str).ok_or_else(|| {
        BackendError::InvalidResponse("Segmind response has no status field".into())
    })?;
    Ok(match status {
        "QUEUED" => Stage::Pending(JobStatus::Queued),
        "PROCESSING" => Stage::Pending(JobStatus::Running),
        "COMPLETED" => Stage::Completed,
        "FAILED" => Stage::Failed(
            v.get("error")
                .and_then(Value::as_str)
                .unwrap_or("Generation failed")
                .to_string(),
        ),
        other => {
            return Err(BackendError::InvalidResponse(format!(
                "Unknown Segmind status {other:?}"
            )))
        }
    })
}

fn parse_result(v: &Value) -> Result<String, BackendError> {
    v.pointer("/images/0/url")
        .or_else(|| v.get("output"))
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| {
            BackendError::InvalidResponse("Segmind request completed without images".into())
        })
}

/// A 422 with `{"status":"FAILED","error":...}` is a failed job, not an API error.
fn failed_from_422(status: u16, body: &str) -> Option<JobStatus> {
    if status != 422 {
        return None;
    }
    match parse_status(&serde_json::from_str::<Value>(body).ok()?) {
        Ok(Stage::Failed(message)) => Some(JobStatus::Failed { message }),
        _ => None,
    }
}

fn detail_text(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        // Plain text or HTML (e.g. 405): keep it short.
        return body.trim().chars().take(200).collect();
    };
    match v.get("error").or_else(|| v.get("message")) {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => v.to_string(),
    }
}

fn api_error(status: u16, body: &str) -> BackendError {
    let detail = detail_text(body);
    let message = match status {
        401 => "invalid SEGMIND_API_KEY".to_string(),
        403 => format!("model restricted for this account ({detail})"),
        404 => format!("model or request not found (results are kept 1 hour) ({detail})"),
        406 => format!("not enough credits, spend limit or rejected parameter ({detail})"),
        _ => detail,
    };
    BackendError::Api {
        provider: "Segmind",
        status,
        message,
    }
}

pub struct SegmindBackend {
    client: Client,
    key: String,
}

/// The key is never printed, not even through `{:?}`.
impl fmt::Debug for SegmindBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SegmindBackend")
            .field("key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl SegmindBackend {
    pub fn new(client: Client, key: String) -> Self {
        Self { client, key }
    }

    /// GET `url` with the key; `Ok(Err(status))` when the job failed (422 FAILED body).
    async fn get_json(
        &self,
        url: &str,
        context: &str,
    ) -> Result<Result<Value, JobStatus>, BackendError> {
        let resp = send_with_retry(
            || self.client.get(url).header("x-api-key", &self.key),
            context,
        )
        .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Some(failed) = failed_from_422(status.as_u16(), &text) {
                return Ok(Err(failed));
            }
            return Err(api_error(status.as_u16(), &text));
        }
        let v = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse Segmind response: {e}"))
        })?;
        Ok(Ok(v))
    }
}

impl ImageBackend for SegmindBackend {
    fn name(&self) -> &'static str {
        "segmind"
    }

    fn locality(&self) -> Locality {
        Locality::Cloud
    }

    async fn capabilities(&self, _model: &str) -> Result<Capabilities, BackendError> {
        Ok(Capabilities {
            model_revision: None,
            aspect_ratios: None,
            native_output_format: false,
            max_references: 0,
        })
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        let body = build_body(req)?;
        eprintln!("Creating Segmind request for: \"{}\"", req.prompt);
        let url = format!("{API_BASE}/{}", req.model);
        // Only 429 is retried (send_with_retry), never an accepted submit: each POST is billed.
        let resp = send_with_retry(
            || {
                self.client
                    .post(&url)
                    .header("x-api-key", &self.key)
                    .json(&body)
            },
            "send Segmind request",
        )
        .await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            return Err(api_error(status, &text));
        }
        let v: Value = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse Segmind response: {e}"))
        })?;
        let id = v
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::InvalidResponse("Response has no request_id".into()))?
            .to_string();
        let status = match parse_status(&v)? {
            Stage::Pending(s) => s,
            // Not expected on submit; let the first poll resolve it.
            Stage::Completed => JobStatus::Running,
            Stage::Failed(message) => JobStatus::Failed { message },
        };
        eprintln!("Segmind request {id} created");
        Ok(JobHandle {
            id,
            status,
            poll_hint: encode_hint(&v),
        })
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        let (status_url, response_url) = job_urls(handle);
        let v = match self.get_json(&status_url, "poll Segmind request").await? {
            Ok(v) => v,
            Err(failed) => return Ok(failed),
        };
        match parse_status(&v)? {
            Stage::Pending(s) => Ok(s),
            Stage::Failed(message) => Ok(JobStatus::Failed { message }),
            Stage::Completed => {
                let v = match self.get_json(&response_url, "fetch Segmind result").await? {
                    Ok(v) => v,
                    Err(failed) => return Ok(failed),
                };
                Ok(JobStatus::Succeeded {
                    output_url: parse_result(&v)?,
                })
            }
        }
    }

    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError> {
        // Public delivery URL: the key is deliberately not sent.
        let resp = self
            .client
            .get(output_url)
            .send()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to download image: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(BackendError::Api {
                provider: "Segmind",
                status: status.as_u16(),
                message: "image download failed".into(),
            });
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to read image bytes: {e}")))?;
        ensure_png(bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::super::OutputFormat;
    use super::*;

    fn req(model: &str, w: u32, h: u32) -> GenerationRequest {
        GenerationRequest {
            prompt: "a cat".into(),
            model: model.into(),
            width: w,
            height: h,
            output_format: OutputFormat::Png,
            references: vec![],
            seed: None,
            steps: None,
        }
    }

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    #[test]
    fn flux_pro_body_uses_custom_size_rounded_to_16() {
        let mut r = req(DEFAULT_MODEL, 1000, 1017);
        r.steps = Some(4);
        let b = build_body(&r).unwrap();
        assert_eq!(
            keys(&b),
            [
                "aspect_ratio",
                "height",
                "output_format",
                "prompt",
                "safety_tolerance",
                "width"
            ]
        );
        assert_eq!(b["aspect_ratio"], "custom");
        assert_eq!(b["width"], 1008);
        assert_eq!(b["height"], 1024);
        assert_eq!(b["output_format"], "png");
        assert_eq!(b["safety_tolerance"], 2);

        r.seed = Some(7);
        assert_eq!(build_body(&r).unwrap()["seed"], 7);
    }

    #[test]
    fn round16_is_nearest_multiple() {
        assert_eq!(round16(256), 256);
        assert_eq!(round16(263), 256);
        assert_eq!(round16(264), 272);
        assert_eq!(round16(1440), 1440);
    }

    #[test]
    fn flux_pro_rejects_sizes_outside_256_to_1440() {
        assert!(build_body(&req(DEFAULT_MODEL, 256, 1440)).is_ok());
        for (w, h) in [(255, 512), (512, 255), (1441, 512), (512, 2048)] {
            let err = build_body(&req(DEFAULT_MODEL, w, h)).unwrap_err();
            assert!(matches!(err, BackendError::ModelUnavailable(_)), "{w}x{h}");
            assert!(err.to_string().contains("256-1440"), "{err}");
        }
    }

    #[test]
    fn flux_schnell_body_range_and_steps() {
        let b = build_body(&req("flux-schnell", 1000, 600)).unwrap();
        assert_eq!(keys(&b), ["height", "prompt", "width"]);
        assert_eq!(b["width"], 1000);

        let mut r = req("flux-schnell", 128, 2048);
        r.steps = Some(4);
        r.seed = Some(9);
        let b = build_body(&r).unwrap();
        assert_eq!(keys(&b), ["height", "prompt", "seed", "steps", "width"]);

        for steps in [0, 9] {
            r.steps = Some(steps);
            assert!(build_body(&r).unwrap_err().to_string().contains("1-8"));
        }
        for steps in [1, 8] {
            r.steps = Some(steps);
            assert!(build_body(&r).is_ok());
        }
        for (w, h) in [(127, 512), (512, 2049)] {
            assert!(build_body(&req("flux-schnell", w, h))
                .unwrap_err()
                .to_string()
                .contains("128-2048"));
        }
    }

    #[test]
    fn unknown_slug_gets_generic_body() {
        let mut r = req("some-new-model", 3000, 100);
        r.steps = Some(50);
        let b = build_body(&r).unwrap();
        assert_eq!(keys(&b), ["height", "prompt", "width"]);
        assert_eq!(b["width"], 3000);
        r.seed = Some(1);
        assert_eq!(
            keys(&build_body(&r).unwrap()),
            ["height", "prompt", "seed", "width"]
        );
    }

    #[tokio::test]
    async fn capabilities_are_static() {
        let b = SegmindBackend::new(Client::new(), "k".into());
        assert_eq!(b.name(), "segmind");
        let caps = b.capabilities("anything").await.unwrap();
        assert_eq!(caps, Capabilities::default());
    }

    #[test]
    fn status_values() {
        let s = |v: Value| parse_status(&v).unwrap();
        assert_eq!(
            s(json!({"status":"QUEUED"})),
            Stage::Pending(JobStatus::Queued)
        );
        assert_eq!(
            s(json!({"status":"PROCESSING"})),
            Stage::Pending(JobStatus::Running)
        );
        assert_eq!(s(json!({"status":"COMPLETED"})), Stage::Completed);
        assert_eq!(
            s(json!({"status":"FAILED","error":"boom"})),
            Stage::Failed("boom".into())
        );
        assert_eq!(
            s(json!({"status":"FAILED"})),
            Stage::Failed("Generation failed".into())
        );
        assert!(matches!(
            parse_status(&json!({"status":"WEIRD"})),
            Err(BackendError::InvalidResponse(_))
        ));
        assert!(parse_status(&json!({})).is_err());
    }

    #[test]
    fn result_url_from_images_or_output() {
        assert_eq!(
            parse_result(&json!({"images":[{"url":"https://images.segmind.com/a.png"}]})).unwrap(),
            "https://images.segmind.com/a.png"
        );
        assert_eq!(
            parse_result(&json!({"output":"https://images.segmind.com/b.png"})).unwrap(),
            "https://images.segmind.com/b.png"
        );
        assert!(parse_result(&json!({"images":[]})).is_err());
        assert!(parse_result(&json!({"output":["x"]})).is_err());
        assert!(parse_result(&json!({})).is_err());
    }

    #[test]
    fn http_422_failed_body_is_a_failed_job() {
        assert_eq!(
            failed_from_422(422, r#"{"status":"FAILED","error":"bad input"}"#),
            Some(JobStatus::Failed {
                message: "bad input".into()
            })
        );
        assert_eq!(
            failed_from_422(500, r#"{"status":"FAILED","error":"x"}"#),
            None
        );
        assert_eq!(failed_from_422(422, r#"{"error":"x"}"#), None);
        assert_eq!(failed_from_422(422, "<html>"), None);
        assert_eq!(failed_from_422(422, r#"{"status":"QUEUED"}"#), None);
    }

    #[test]
    fn api_errors_are_mapped() {
        let msg = |s, b| api_error(s, b).to_string();
        assert!(msg(401, r#"{"error":"x"}"#).contains("invalid SEGMIND_API_KEY"));
        assert!(msg(403, r#"{"error":"x"}"#).contains("model restricted for this account"));
        assert!(msg(404, r#"{"error":"gone"}"#).contains("results are kept 1 hour"));
        assert!(msg(404, r#"{"error":"gone"}"#).contains("gone"));
        assert!(msg(406, r#"{"error":"x"}"#).contains("not enough credits"));
        assert_eq!(
            msg(400, r#"{"error":"bad prompt"}"#),
            "Segmind API returned 400: bad prompt"
        );
        assert!(msg(405, "  <html>Method Not Allowed</html> ").contains("Method Not Allowed"));
        let long = "x".repeat(1000);
        assert!(msg(500, &long).len() < 300);
    }

    #[test]
    fn poll_hint_roundtrip_and_fallbacks() {
        let hint = encode_hint(&json!({
            "request_id": "r1",
            "status_url": "https://api.segmind.com/v2/requests/r1/status",
            "response_url": "https://api.segmind.com/v2/requests/r1"
        }));
        let h = JobHandle {
            id: "r1".into(),
            status: JobStatus::Queued,
            poll_hint: hint,
        };
        assert_eq!(
            job_urls(&h),
            (
                "https://api.segmind.com/v2/requests/r1/status".to_string(),
                "https://api.segmind.com/v2/requests/r1".to_string()
            )
        );

        // legacy poll_url stands in for status_url
        let hint = encode_hint(&json!({"poll_url": "https://x/poll"}));
        let h = JobHandle {
            id: "r2".into(),
            status: JobStatus::Queued,
            poll_hint: hint,
        };
        assert_eq!(
            job_urls(&h),
            (
                "https://x/poll".to_string(),
                "https://api.segmind.com/v2/requests/r2".to_string()
            )
        );

        assert_eq!(encode_hint(&json!({"request_id": "r3"})), None);
        let h = JobHandle {
            id: "r3".into(),
            status: JobStatus::Queued,
            poll_hint: None,
        };
        assert_eq!(
            job_urls(&h),
            (
                "https://api.segmind.com/v2/requests/r3/status".to_string(),
                "https://api.segmind.com/v2/requests/r3".to_string()
            )
        );
    }

    #[test]
    fn debug_redacts_key() {
        let secret = "SUPER_SECRET_KEY";
        let b = SegmindBackend::new(Client::new(), secret.into());
        assert!(!format!("{b:?}").contains(secret));
        let e = api_error(401, r#"{"error":"nope"}"#);
        assert!(!format!("{e} {e:?}").contains(secret));
        assert!(!build_body(&req(DEFAULT_MODEL, 512, 512))
            .unwrap()
            .to_string()
            .contains(secret));
    }
}
