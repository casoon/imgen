//! fal.ai adapter: queue API on queue.fal.run.

use std::fmt;

use reqwest::Client;
use serde_json::{json, Value};

use super::higgsfield::ensure_png;
use super::replicate::send_with_retry;
use super::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
};

const QUEUE_BASE: &str = "https://queue.fal.run";

/// Endpoint a fal.ai job uses when neither the job nor `--model` names one.
pub const DEFAULT_MODEL: &str = "fal-ai/flux/dev";

// ---------------------------------------------------------------------------
// Models: a few known endpoints with their parameters; any other id is allowed
// and gets a generic body (fal hosts thousands of endpoints).
// ---------------------------------------------------------------------------

struct ModelSpec {
    id: &'static str,
    /// Accepts `output_format` and `enable_safety_checker`.
    output_format: bool,
    /// Valid `num_inference_steps`; `None` when the model has no such parameter.
    steps: Option<(u32, u32)>,
}

const MODELS: &[ModelSpec] = &[
    ModelSpec {
        id: DEFAULT_MODEL,
        output_format: true,
        steps: Some((1, 50)),
    },
    ModelSpec {
        id: "fal-ai/flux/schnell",
        output_format: true,
        steps: Some((1, 12)),
    },
    ModelSpec {
        id: "fal-ai/flux-pro/v1.1",
        output_format: true,
        steps: None,
    },
];

/// JSON body of a submit request for `req`. Pure; no credentials involved.
fn build_body(req: &GenerationRequest) -> Result<Value, BackendError> {
    let spec = MODELS.iter().find(|m| m.id == req.model);
    let mut body = json!({
        "prompt": req.prompt,
        "image_size": {"width": req.width, "height": req.height},
        "num_images": 1,
    });
    let map = body.as_object_mut().expect("object literal");
    if let Some(seed) = req.seed {
        map.insert("seed".into(), json!(seed));
    }
    let Some(spec) = spec else {
        return Ok(body);
    };
    if spec.output_format {
        map.insert("output_format".into(), json!("png"));
    }
    if let (Some((min, max)), Some(steps)) = (spec.steps, req.steps) {
        if !(min..=max).contains(&steps) {
            return Err(BackendError::ModelUnavailable(format!(
                "{} accepts {min} to {max} inference steps, got {steps}",
                spec.id
            )));
        }
        map.insert("num_inference_steps".into(), json!(steps));
    }
    if spec.steps.is_some() {
        map.insert("enable_safety_checker".into(), json!(true));
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// Pure helpers: URLs, poll hint, status, result, errors
// ---------------------------------------------------------------------------

/// Status and result URLs when the submit response names none: they use only the first two
/// path segments (owner/app) of the model id, never subpaths.
fn fallback_urls(model: &str, request_id: &str) -> (String, String) {
    let app: Vec<&str> = model.split('/').take(2).collect();
    let base = format!("{QUEUE_BASE}/{}/requests/{request_id}", app.join("/"));
    (format!("{base}/status"), base)
}

/// `JobHandle::poll_hint` is `"{status_url}\n{response_url}"`.
fn encode_hint(status_url: &str, response_url: &str) -> String {
    format!("{status_url}\n{response_url}")
}

fn decode_hint(hint: &str) -> Option<(&str, &str)> {
    hint.split_once('\n')
        .filter(|(s, r)| !s.is_empty() && !r.is_empty())
}

/// What a status poll says: a final-for-now status, or "completed, fetch the result".
#[derive(Debug, PartialEq)]
enum Poll {
    Status(JobStatus),
    FetchResult,
}

fn parse_status(v: &Value) -> Result<Poll, BackendError> {
    let status = v.get("status").and_then(Value::as_str).ok_or_else(|| {
        BackendError::InvalidResponse("fal.ai response has no status field".into())
    })?;
    Ok(match status {
        "IN_QUEUE" => Poll::Status(JobStatus::Queued),
        "IN_PROGRESS" => Poll::Status(JobStatus::Running),
        "COMPLETED" => match v.get("error").filter(|e| !e.is_null()) {
            Some(err) => {
                let mut message = err
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| err.to_string());
                if let Some(kind) = v.get("error_type").and_then(Value::as_str) {
                    message = format!("{message} ({kind})");
                }
                Poll::Status(JobStatus::Failed { message })
            }
            None => Poll::FetchResult,
        },
        other => {
            return Err(BackendError::InvalidResponse(format!(
                "Unknown fal.ai status {other:?}"
            )))
        }
    })
}

/// The finished request's response: first image URL, or a failure when the safety checker fired.
fn parse_result(v: &Value) -> Result<JobStatus, BackendError> {
    if v.pointer("/has_nsfw_concepts/0").and_then(Value::as_bool) == Some(true) {
        return Ok(JobStatus::Failed {
            message: "blocked by fal.ai's safety checker (nsfw)".into(),
        });
    }
    let url = v
        .pointer("/images/0/url")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BackendError::InvalidResponse("fal.ai request completed without images".into())
        })?;
    Ok(JobStatus::Succeeded {
        output_url: url.to_string(),
    })
}

fn detail_text(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return body.trim().to_string();
    };
    let detail = v.get("detail").unwrap_or(&v);
    fn one(d: &Value) -> String {
        match d {
            Value::String(s) => s.clone(),
            Value::Object(o) => {
                let Some(msg) = o
                    .get("msg")
                    .or_else(|| o.get("message"))
                    .and_then(Value::as_str)
                else {
                    return d.to_string();
                };
                let loc: Vec<String> = o
                    .get("loc")
                    .and_then(Value::as_array)
                    .map(|l| {
                        l.iter()
                            .map(|p| {
                                p.as_str()
                                    .map(String::from)
                                    .unwrap_or_else(|| p.to_string())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if loc.is_empty() {
                    msg.to_string()
                } else {
                    format!("{}: {msg}", loc.join("."))
                }
            }
            other => other.to_string(),
        }
    }
    match detail {
        Value::Array(items) => items.iter().map(one).collect::<Vec<_>>().join("; "),
        other => one(other),
    }
}

fn api_error(status: u16, body: &str, error_type: Option<&str>) -> BackendError {
    let mut message = detail_text(body);
    if matches!(status, 401 | 403) {
        message = format!("invalid FAL_KEY or no access ({message})");
    }
    if let Some(kind) = error_type {
        message = format!("{message} (error type {kind})");
    }
    BackendError::Api {
        provider: "fal.ai",
        status,
        message,
    }
}

async fn api_failure(resp: reqwest::Response) -> BackendError {
    let status = resp.status().as_u16();
    let error_type = resp
        .headers()
        .get("x-fal-error-type")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let text = resp.text().await.unwrap_or_default();
    api_error(status, &text, error_type.as_deref())
}

pub struct FalBackend {
    client: Client,
    key: String,
}

/// The key is never printed, not even through `{:?}`.
impl fmt::Debug for FalBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FalBackend")
            .field("key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl FalBackend {
    pub fn new(client: Client, key: String) -> Self {
        Self { client, key }
    }

    fn auth(&self) -> String {
        format!("Key {}", self.key)
    }

    /// GET a queue URL with credentials and parse the JSON answer.
    async fn get_json(&self, url: &str, what: &str) -> Result<Value, BackendError> {
        let auth = self.auth();
        let resp =
            send_with_retry(|| self.client.get(url).header("Authorization", &auth), what).await?;
        if !resp.status().is_success() {
            return Err(api_failure(resp).await);
        }
        resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse fal.ai answer: {e}"))
        })
    }
}

impl ImageBackend for FalBackend {
    fn name(&self) -> &'static str {
        "fal"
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
        eprintln!("Creating fal.ai request for: \"{}\"", req.prompt);
        let auth = self.auth();
        let url = format!("{QUEUE_BASE}/{}", req.model);
        let resp = send_with_retry(
            || {
                self.client
                    .post(&url)
                    .header("Authorization", &auth)
                    .json(&body)
            },
            "send fal.ai request",
        )
        .await?;
        if !resp.status().is_success() {
            return Err(api_failure(resp).await);
        }
        let v: Value = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse fal.ai response: {e}"))
        })?;
        let id = v
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::InvalidResponse("Response has no request_id".into()))?
            .to_string();
        let (fb_status, fb_response) = fallback_urls(&req.model, &id);
        let field = |name: &str, fallback: String| {
            v.get(name)
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or(fallback)
        };
        let poll_hint = encode_hint(
            &field("status_url", fb_status),
            &field("response_url", fb_response),
        );
        eprintln!("fal.ai request {id} created");
        Ok(JobHandle {
            id,
            status: JobStatus::Queued,
            poll_hint: Some(poll_hint),
        })
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        let (status_url, response_url) = handle
            .poll_hint
            .as_deref()
            .and_then(decode_hint)
            .ok_or_else(|| {
                BackendError::InvalidResponse("fal.ai job handle has no status URLs".into())
            })?;
        let v = self.get_json(status_url, "poll fal.ai request").await?;
        match parse_status(&v)? {
            Poll::Status(s) => Ok(s),
            Poll::FetchResult => {
                let v = self.get_json(response_url, "fetch fal.ai result").await?;
                parse_result(&v)
            }
        }
    }

    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError> {
        // Delivery URL: credentials are deliberately not sent.
        let resp = self
            .client
            .get(output_url)
            .send()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to download image: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(BackendError::Api {
                provider: "fal.ai",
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

    fn req(model: &str, seed: Option<u64>, steps: Option<u32>) -> GenerationRequest {
        GenerationRequest {
            prompt: "a cat".into(),
            model: model.into(),
            width: 1024,
            height: 768,
            output_format: OutputFormat::Png,
            references: vec![],
            seed,
            steps,
        }
    }

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    #[test]
    fn flux_dev_body() {
        let b = build_body(&req(DEFAULT_MODEL, Some(7), Some(28))).unwrap();
        assert_eq!(
            keys(&b),
            [
                "enable_safety_checker",
                "image_size",
                "num_images",
                "num_inference_steps",
                "output_format",
                "prompt",
                "seed"
            ]
        );
        assert_eq!(b["image_size"], json!({"width":1024,"height":768}));
        assert_eq!(b["num_images"], 1);
        assert_eq!(b["output_format"], "png");
        assert_eq!(b["enable_safety_checker"], true);
        let b = build_body(&req(DEFAULT_MODEL, None, None)).unwrap();
        assert_eq!(
            keys(&b),
            [
                "enable_safety_checker",
                "image_size",
                "num_images",
                "output_format",
                "prompt"
            ]
        );
    }

    #[test]
    fn flux_schnell_body_and_steps_range() {
        let b = build_body(&req("fal-ai/flux/schnell", None, Some(4))).unwrap();
        assert_eq!(b["num_inference_steps"], 4);
        assert!(b.get("seed").is_none());
        assert!(build_body(&req("fal-ai/flux/schnell", None, Some(12))).is_ok());
        let e = build_body(&req("fal-ai/flux/schnell", None, Some(13))).unwrap_err();
        assert!(matches!(e, BackendError::ModelUnavailable(_)));
        assert!(e.to_string().contains("1 to 12"));
    }

    #[test]
    fn flux_dev_steps_range() {
        assert!(build_body(&req(DEFAULT_MODEL, None, Some(1))).is_ok());
        assert!(build_body(&req(DEFAULT_MODEL, None, Some(50))).is_ok());
        assert!(build_body(&req(DEFAULT_MODEL, None, Some(0))).is_err());
        assert!(build_body(&req(DEFAULT_MODEL, None, Some(51))).is_err());
    }

    #[test]
    fn flux_pro_ignores_steps() {
        let b = build_body(&req("fal-ai/flux-pro/v1.1", Some(1), Some(99))).unwrap();
        assert_eq!(
            keys(&b),
            [
                "image_size",
                "num_images",
                "output_format",
                "prompt",
                "seed"
            ]
        );
    }

    #[test]
    fn unknown_model_gets_generic_body() {
        let b = build_body(&req("fal-ai/some/other-model", Some(3), Some(99))).unwrap();
        assert_eq!(keys(&b), ["image_size", "num_images", "prompt", "seed"]);
        let b = build_body(&req("acme/x", None, None)).unwrap();
        assert_eq!(keys(&b), ["image_size", "num_images", "prompt"]);
    }

    #[test]
    fn status_parsing() {
        let p = |v: Value| parse_status(&v).unwrap();
        assert_eq!(
            p(json!({"status":"IN_QUEUE","queue_position":2})),
            Poll::Status(JobStatus::Queued)
        );
        assert_eq!(
            p(json!({"status":"IN_PROGRESS"})),
            Poll::Status(JobStatus::Running)
        );
        assert_eq!(p(json!({"status":"COMPLETED"})), Poll::FetchResult);
        assert_eq!(
            p(json!({"status":"COMPLETED","error":null})),
            Poll::FetchResult
        );
        assert_eq!(
            p(json!({"status":"COMPLETED","error":"boom","error_type":"runtime_error"})),
            Poll::Status(JobStatus::Failed {
                message: "boom (runtime_error)".into()
            })
        );
        assert_eq!(
            p(json!({"status":"COMPLETED","error":"boom"})),
            Poll::Status(JobStatus::Failed {
                message: "boom".into()
            })
        );
        assert!(matches!(
            parse_status(&json!({"status":"WEIRD"})),
            Err(BackendError::InvalidResponse(_))
        ));
        assert!(parse_status(&json!({})).is_err());
    }

    #[test]
    fn result_parsing() {
        assert_eq!(
            parse_result(&json!({"images":[{"url":"https://v3.fal.media/x.png"}],"has_nsfw_concepts":[false]}))
                .unwrap(),
            JobStatus::Succeeded {
                output_url: "https://v3.fal.media/x.png".into()
            }
        );
        assert!(matches!(
            parse_result(&json!({"images":[{"url":"https://x/y.png"}],"has_nsfw_concepts":[true]})).unwrap(),
            JobStatus::Failed { message } if message.contains("nsfw")
        ));
        assert!(matches!(
            parse_result(&json!({"images":[]})),
            Err(BackendError::InvalidResponse(_))
        ));
        assert!(parse_result(&json!({})).is_err());
    }

    #[test]
    fn fallback_urls_use_owner_and_app_only() {
        let (s, r) = fallback_urls("fal-ai/flux-pro/v1.1", "abc");
        assert_eq!(
            s,
            "https://queue.fal.run/fal-ai/flux-pro/requests/abc/status"
        );
        assert_eq!(r, "https://queue.fal.run/fal-ai/flux-pro/requests/abc");
        let (s, _) = fallback_urls(DEFAULT_MODEL, "id1");
        assert_eq!(s, "https://queue.fal.run/fal-ai/flux/requests/id1/status");
    }

    #[test]
    fn poll_hint_round_trips() {
        let h = encode_hint("https://q/s", "https://q/r");
        assert_eq!(decode_hint(&h), Some(("https://q/s", "https://q/r")));
        assert_eq!(decode_hint("https://q/s"), None);
        assert_eq!(decode_hint(""), None);
    }

    #[test]
    fn api_errors_carry_detail_and_hints() {
        let e = api_error(
            422,
            r#"{"detail":[{"loc":["body","prompt"],"msg":"field required","type":"missing"},{"msg":"bad size"}]}"#,
            None,
        );
        let msg = e.to_string();
        assert!(msg.contains("fal.ai API returned 422"));
        assert!(
            msg.contains("body.prompt: field required; bad size"),
            "{msg}"
        );

        let e = api_error(
            500,
            r#"{"detail":"worker crashed","error_type":"internal"}"#,
            Some("request_timeout"),
        );
        let msg = e.to_string();
        assert!(msg.contains("worker crashed") && msg.contains("request_timeout"));

        for status in [401, 403] {
            assert!(api_error(status, r#"{"detail":"nope"}"#, None)
                .to_string()
                .contains("invalid FAL_KEY or no access (nope)"));
        }
        assert!(api_error(502, "bad gateway", None)
            .to_string()
            .contains("bad gateway"));
    }

    #[test]
    fn debug_redacts_key() {
        let key = "SUPER_SECRET_FAL_KEY";
        let b = FalBackend::new(Client::new(), key.into());
        assert!(!format!("{b:?}").contains(key));
        assert_eq!(b.auth(), format!("Key {key}"));
    }

    #[tokio::test]
    async fn capabilities_are_free_size() {
        let b = FalBackend::new(Client::new(), "k".into());
        let caps = b.capabilities("anything/at-all").await.unwrap();
        assert_eq!(caps.aspect_ratios, None);
        assert_eq!(caps.max_references, 0);
        assert_eq!(caps.model_revision, None);
        assert!(!caps.native_output_format);
        assert_eq!(b.name(), "fal");
    }
}
