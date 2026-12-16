//! Higgsfield adapter: asynchronous requests against api.higgsfield.ai.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::replicate::{best_aspect_ratio, send_with_retry};
use super::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
};

const API_BASE: &str = "https://api.higgsfield.ai";
const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const Z_IMAGE_MAX_PROMPT: usize = 800;

// ---------------------------------------------------------------------------
// Static model table (Higgsfield has no model-list endpoint)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Soul,
    Recraft,
    Grok,
    ZImage,
}

struct ModelSpec {
    id: &'static str,
    kind: Kind,
    ratios: &'static [&'static str],
    /// Resolution strings (case-sensitive) for max side <= 1024 and above.
    low: &'static str,
    high: &'static str,
}

const MODELS: &[ModelSpec] = &[
    ModelSpec {
        id: DEFAULT_MODEL,
        kind: Kind::Soul,
        ratios: &["9:16", "16:9", "4:3", "3:4", "1:1", "2:3", "3:2"],
        low: "720p",
        high: "1080p",
    },
    ModelSpec {
        id: "recraft/v4.1/pro/text-to-image",
        kind: Kind::Recraft,
        ratios: &[
            "1:1", "2:1", "1:2", "3:2", "2:3", "4:3", "3:4", "5:4", "4:5", "6:10", "14:10",
            "10:14", "16:9", "9:16",
        ],
        low: "2k",
        high: "2k",
    },
    ModelSpec {
        id: "xai/grok-imagine-image-2.0",
        kind: Kind::Grok,
        ratios: &[
            "1:1", "1:2", "2:1", "3:2", "2:3", "4:3", "3:4", "16:9", "9:16",
        ],
        low: "1k",
        high: "2k",
    },
    ModelSpec {
        id: "z-image/turbo",
        kind: Kind::ZImage,
        ratios: &[
            "1:1", "2:3", "3:2", "3:4", "4:3", "7:9", "9:7", "9:16", "16:9", "21:9",
        ],
        low: "1k",
        high: "2k",
    },
];

fn find_model(model: &str) -> Result<&'static ModelSpec, BackendError> {
    MODELS.iter().find(|m| m.id == model).ok_or_else(|| {
        let known: Vec<&str> = MODELS.iter().map(|m| m.id).collect();
        BackendError::ModelUnavailable(format!(
            "Unknown Higgsfield model {model}; known endpoint ids: {}",
            known.join(", ")
        ))
    })
}

/// JSON body of a submit request for `req`. Pure; no credentials involved.
fn build_body(req: &GenerationRequest) -> Result<Value, BackendError> {
    let spec = find_model(&req.model)?;
    let allowed: Vec<String> = spec.ratios.iter().map(|r| r.to_string()).collect();
    let ratio = best_aspect_ratio(req.width, req.height, &allowed);
    let resolution = if req.width.max(req.height) <= 1024 {
        spec.low
    } else {
        spec.high
    };

    if spec.kind == Kind::ZImage && req.prompt.chars().count() > Z_IMAGE_MAX_PROMPT {
        return Err(BackendError::ModelUnavailable(format!(
            "Prompt is {} characters; {} accepts at most {Z_IMAGE_MAX_PROMPT}",
            req.prompt.chars().count(),
            spec.id
        )));
    }

    let mut body = json!({
        "prompt": req.prompt,
        "aspect_ratio": ratio,
        "resolution": resolution,
    });
    let map = body.as_object_mut().expect("object literal");
    match spec.kind {
        Kind::Soul => {
            map.insert("batch_size".into(), json!(1));
            if let Some(seed) = req.seed.filter(|s| (1..=1_000_000).contains(s)) {
                map.insert("seed".into(), json!(seed));
            }
        }
        Kind::Recraft => {
            map.insert("output_format".into(), json!("png"));
        }
        Kind::Grok => {
            map.insert("quality".into(), json!("medium"));
        }
        Kind::ZImage => {
            if let Some(seed) = req.seed.filter(|s| *s <= 2_147_483_647) {
                map.insert("seed".into(), json!(seed));
            }
        }
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// Pure helpers: auth, idempotency, status, errors
// ---------------------------------------------------------------------------

fn auth_value(key_id: &str, secret: &str) -> String {
    format!("Key {key_id}:{secret}")
}

fn idempotency_key(body: &str, nanos: u128) -> String {
    let mut h = Sha256::new();
    h.update(body.as_bytes());
    h.update(nanos.to_le_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_status(v: &Value) -> Result<JobStatus, BackendError> {
    let status = v.get("status").and_then(Value::as_str).ok_or_else(|| {
        BackendError::InvalidResponse("Higgsfield response has no status field".into())
    })?;
    Ok(match status {
        "queued" => JobStatus::Queued,
        "in_progress" => JobStatus::Running,
        "completed" => {
            let url = v
                .pointer("/images/0/url")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    BackendError::InvalidResponse(
                        "Higgsfield request completed without images".into(),
                    )
                })?;
            JobStatus::Succeeded {
                output_url: url.to_string(),
            }
        }
        "failed" => JobStatus::Failed {
            message: v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Generation failed")
                .to_string(),
        },
        "nsfw" => JobStatus::Failed {
            message: "blocked by Higgsfield's content filter (nsfw)".into(),
        },
        "canceled" => JobStatus::Cancelled {
            message: "canceled".into(),
        },
        other => {
            return Err(BackendError::InvalidResponse(format!(
                "Unknown Higgsfield status {other:?}"
            )))
        }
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
            Value::Object(o) => o
                .get("message")
                .or_else(|| o.get("msg"))
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| d.to_string()),
            other => other.to_string(),
        }
    }
    match detail {
        Value::Array(items) => items.iter().map(one).collect::<Vec<_>>().join("; "),
        other => one(other),
    }
}

fn api_error(status: u16, body: &str, correlation_id: Option<&str>) -> BackendError {
    let mut message = detail_text(body);
    match status {
        403 => message = format!("insufficient balance or access denied ({message})"),
        404 => {
            message = format!("model not enabled for this account or request not found ({message})")
        }
        _ => {}
    }
    if let Some(id) = correlation_id {
        message = format!("{message} (correlation id {id})");
    }
    BackendError::Api {
        provider: "Higgsfield",
        status,
        message,
    }
}

async fn api_failure(resp: reqwest::Response) -> BackendError {
    let status = resp.status().as_u16();
    let correlation = resp
        .headers()
        .get("x-correlation-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let text = resp.text().await.unwrap_or_default();
    api_error(status, &text, correlation.as_deref())
}

/// Callers always get PNG: re-encode JPEG/WebP deliveries.
fn ensure_png(bytes: Vec<u8>) -> Result<Vec<u8>, BackendError> {
    if bytes.starts_with(PNG_MAGIC) {
        return Ok(bytes);
    }
    let img = image::load_from_memory(&bytes).map_err(|e| {
        BackendError::InvalidResponse(format!("Failed to decode downloaded image: {e}"))
    })?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| BackendError::InvalidResponse(format!("Failed to encode PNG: {e}")))?;
    Ok(out.into_inner())
}

/// Endpoint a Higgsfield job uses when neither the job nor `--model` names one.
pub const DEFAULT_MODEL: &str = "higgsfield-ai/soul/v2/standard";

pub struct HiggsfieldBackend {
    client: Client,
    key_id: String,
    secret: String,
}

/// The credentials are never printed, not even through `{:?}`.
impl fmt::Debug for HiggsfieldBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HiggsfieldBackend")
            .field("key_id", &"<redacted>")
            .field("secret", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl HiggsfieldBackend {
    pub fn new(client: Client, key_id: String, secret: String) -> Self {
        Self {
            client,
            key_id,
            secret,
        }
    }
}

impl ImageBackend for HiggsfieldBackend {
    fn name(&self) -> &'static str {
        "higgsfield"
    }

    fn locality(&self) -> Locality {
        Locality::Cloud
    }

    async fn capabilities(&self, model: &str) -> Result<Capabilities, BackendError> {
        let spec = find_model(model)?;
        Ok(Capabilities {
            model_revision: None,
            aspect_ratios: Some(spec.ratios.iter().map(|r| r.to_string()).collect()),
            // Output is always re-encoded to PNG, so WebP is converted locally.
            native_output_format: false,
            max_references: 0,
        })
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        let body = build_body(req)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let key = idempotency_key(&body.to_string(), nanos);
        let auth = auth_value(&self.key_id, &self.secret);
        let url = format!("{API_BASE}/{}", req.model);

        eprintln!("Creating Higgsfield request for: \"{}\"", req.prompt);
        let resp = send_with_retry(
            || {
                self.client
                    .post(&url)
                    .header("Authorization", &auth)
                    .header("Idempotency-Key", &key)
                    .json(&body)
            },
            "send Higgsfield request",
        )
        .await?;

        if !resp.status().is_success() {
            return Err(api_failure(resp).await);
        }
        let v: Value = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse Higgsfield response: {e}"))
        })?;
        let id = v
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::InvalidResponse("Response has no request_id".into()))?
            .to_string();
        let poll_hint = v
            .get("status_url")
            .and_then(Value::as_str)
            .map(String::from);
        let status = parse_status(&v)?;
        eprintln!("Higgsfield request {id} created");
        Ok(JobHandle {
            id,
            status,
            poll_hint,
        })
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        let url = handle
            .poll_hint
            .clone()
            .unwrap_or_else(|| format!("{API_BASE}/requests/{}/status", handle.id));
        let auth = auth_value(&self.key_id, &self.secret);
        let resp = send_with_retry(
            || self.client.get(&url).header("Authorization", &auth),
            "poll Higgsfield request",
        )
        .await?;
        if !resp.status().is_success() {
            return Err(api_failure(resp).await);
        }
        let v: Value = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse Higgsfield status: {e}"))
        })?;
        parse_status(&v)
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
                provider: "Higgsfield",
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

    fn req(model: &str, w: u32, h: u32, seed: Option<u64>) -> GenerationRequest {
        GenerationRequest {
            prompt: "a cat".into(),
            model: model.into(),
            width: w,
            height: h,
            output_format: OutputFormat::Png,
            references: vec![],
            seed,
            steps: None,
        }
    }

    #[test]
    fn soul_body_and_seed_range() {
        let b = build_body(&req(DEFAULT_MODEL, 1024, 768, Some(42))).unwrap();
        assert_eq!(
            b,
            json!({"prompt":"a cat","aspect_ratio":"4:3","resolution":"720p","batch_size":1,"seed":42})
        );
        let b = build_body(&req(DEFAULT_MODEL, 1536, 1024, None)).unwrap();
        assert_eq!(b["resolution"], "1080p");
        assert!(b.get("seed").is_none());
        for s in [0, 1_000_001] {
            let b = build_body(&req(DEFAULT_MODEL, 512, 512, Some(s))).unwrap();
            assert!(b.get("seed").is_none(), "seed {s}");
        }
        let b = build_body(&req(DEFAULT_MODEL, 512, 512, Some(1_000_000))).unwrap();
        assert_eq!(b["seed"], 1_000_000);
    }

    #[test]
    fn recraft_body_has_only_known_fields() {
        let b = build_body(&req("recraft/v4.1/pro/text-to-image", 1024, 1024, Some(5))).unwrap();
        assert_eq!(
            b,
            json!({"prompt":"a cat","aspect_ratio":"1:1","resolution":"2k","output_format":"png"})
        );
        let b = build_body(&req("recraft/v4.1/pro/text-to-image", 3000, 1500, None)).unwrap();
        assert_eq!(b["resolution"], "2k");
        assert_eq!(b["aspect_ratio"], "2:1");
    }

    #[test]
    fn grok_body() {
        let b = build_body(&req("xai/grok-imagine-image-2.0", 1920, 1080, Some(3))).unwrap();
        assert_eq!(
            b,
            json!({"prompt":"a cat","aspect_ratio":"16:9","resolution":"2k","quality":"medium"})
        );
        let b = build_body(&req("xai/grok-imagine-image-2.0", 1024, 1024, None)).unwrap();
        assert_eq!(b["resolution"], "1k");
    }

    #[test]
    fn z_image_body_seed_and_prompt_limit() {
        let b = build_body(&req("z-image/turbo", 1024, 1024, Some(0))).unwrap();
        assert_eq!(b["seed"], 0);
        assert_eq!(b["resolution"], "1k");
        let b = build_body(&req("z-image/turbo", 2048, 880, Some(2_147_483_648))).unwrap();
        assert!(b.get("seed").is_none());
        assert_eq!(b["aspect_ratio"], "21:9");
        assert_eq!(b["resolution"], "2k");

        let mut r = req("z-image/turbo", 512, 512, None);
        r.prompt = "x".repeat(800);
        assert!(build_body(&r).is_ok());
        r.prompt = "x".repeat(801);
        assert!(build_body(&r).unwrap_err().to_string().contains("800"));
    }

    #[tokio::test]
    async fn unknown_model_names_known_endpoints() {
        let b = HiggsfieldBackend::new(Client::new(), "id".into(), "sec".into());
        let err = b.capabilities("nope/x").await.unwrap_err();
        assert!(matches!(err, BackendError::ModelUnavailable(_)));
        let msg = err.to_string();
        assert!(msg.contains(DEFAULT_MODEL) && msg.contains("z-image/turbo"));
        assert!(build_body(&req("nope/x", 1, 1, None)).is_err());
    }

    #[tokio::test]
    async fn capabilities_of_known_model() {
        let b = HiggsfieldBackend::new(Client::new(), "id".into(), "sec".into());
        let caps = b.capabilities(DEFAULT_MODEL).await.unwrap();
        assert_eq!(caps.max_references, 0);
        assert_eq!(caps.model_revision, None);
        assert!(!caps.native_output_format);
        assert!(caps.aspect_ratios.unwrap().contains(&"9:16".to_string()));
    }

    #[test]
    fn status_mapping() {
        let s = |v: Value| parse_status(&v).unwrap();
        assert_eq!(s(json!({"status":"queued"})), JobStatus::Queued);
        assert_eq!(s(json!({"status":"in_progress"})), JobStatus::Running);
        assert_eq!(
            s(json!({"status":"completed","images":[{"url":"https://cdn/x.jpg"}]})),
            JobStatus::Succeeded {
                output_url: "https://cdn/x.jpg".into()
            }
        );
        assert_eq!(
            s(json!({"status":"failed","error":"boom"})),
            JobStatus::Failed {
                message: "boom".into()
            }
        );
        assert_eq!(
            s(json!({"status":"failed"})),
            JobStatus::Failed {
                message: "Generation failed".into()
            }
        );
        assert!(matches!(
            s(json!({"status":"nsfw"})),
            JobStatus::Failed { message } if message.contains("nsfw")
        ));
        assert!(matches!(
            s(json!({"status":"canceled"})),
            JobStatus::Cancelled { .. }
        ));
        assert!(matches!(
            parse_status(&json!({"status":"completed","images":[]})),
            Err(BackendError::InvalidResponse(_))
        ));
        assert!(parse_status(&json!({"status":"weird"})).is_err());
    }

    #[test]
    fn api_errors_carry_detail_and_correlation_id() {
        let e = api_error(400, r#"{"detail":"bad prompt"}"#, Some("corr-1"));
        let msg = e.to_string();
        assert!(msg.contains("400") && msg.contains("bad prompt") && msg.contains("corr-1"));

        let e = api_error(
            422,
            r#"{"detail":[{"msg":"too long"},{"msg":"bad ratio"}]}"#,
            None,
        );
        assert!(e.to_string().contains("too long; bad ratio"));

        let e = api_error(400, r#"{"detail":{"code":"x","message":"obj msg"}}"#, None);
        assert!(e.to_string().contains("obj msg"));

        assert!(api_error(403, r#"{"detail":"no"}"#, None)
            .to_string()
            .contains("insufficient balance"));
        assert!(api_error(404, r#"{"detail":"no"}"#, None)
            .to_string()
            .contains("not enabled"));
    }

    #[test]
    fn auth_header_format_and_secret_hygiene() {
        assert_eq!(auth_value("kid", "sec"), "Key kid:sec");
        let secret = "SUPER_SECRET_VALUE";
        let b = HiggsfieldBackend::new(Client::new(), "KEY_ID_VALUE".into(), secret.into());
        let dbg = format!("{b:?}");
        assert!(!dbg.contains(secret) && !dbg.contains("KEY_ID_VALUE"));
        let e = api_error(401, r#"{"detail":"unauthorized"}"#, Some("c"));
        assert!(!format!("{e} {e:?}").contains(secret));
        let body = build_body(&req(DEFAULT_MODEL, 512, 512, None))
            .unwrap()
            .to_string();
        assert!(!body.contains(secret));
    }

    #[test]
    fn idempotency_key_is_stable_per_input() {
        let a = idempotency_key("{}", 1);
        assert_eq!(a, idempotency_key("{}", 1));
        assert_ne!(a, idempotency_key("{}", 2));
        assert_ne!(a, idempotency_key("{ }", 1));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn non_png_output_is_reencoded() {
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([10, 200, 10]));
        let mut jpg = std::io::Cursor::new(Vec::new());
        img.write_to(&mut jpg, image::ImageFormat::Jpeg).unwrap();
        let out = ensure_png(jpg.into_inner()).unwrap();
        assert!(out.starts_with(PNG_MAGIC));

        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert_eq!(ensure_png(png.clone()).unwrap(), png);
        assert!(ensure_png(b"garbage".to_vec()).is_err());
    }
}
