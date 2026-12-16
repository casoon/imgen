//! Replicate adapter: model/schema resolution, prediction requests, polling and download.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
    OutputFormat,
};

const REPLICATE_API_BASE: &str = "https://api.replicate.com/v1";
const MAX_RETRIES: u32 = 5;
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Replicate API types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct PredictionRequest {
    version: String,
    input: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct PredictionResponse {
    id: String,
    status: String,
    output: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
    urls: Option<PredictionUrls>,
}

#[derive(Debug, Deserialize)]
struct PredictionUrls {
    get: String,
}

#[derive(Debug, Deserialize)]
struct ModelResponse {
    latest_version: Option<ModelVersion>,
}

#[derive(Debug, Deserialize)]
struct ModelVersion {
    id: String,
    openapi_schema: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Model resolution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ResolvedModel {
    version: String,
    /// Allowed aspect_ratio values from the model schema, if the model uses aspect_ratio.
    aspect_ratios: Option<Vec<String>>,
    /// Whether the model supports output_format / output_quality parameters.
    has_output_format: bool,
    /// Whether the model schema has a `seed` input.
    has_seed: bool,
    /// Name of the step-count input the schema offers, if any.
    steps_param: Option<&'static str>,
}

impl ResolvedModel {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            model_revision: Some(self.version.clone()),
            aspect_ratios: self.aspect_ratios.clone(),
            native_output_format: self.has_output_format,
            max_references: 0,
        }
    }
}

fn resolve_from_response(
    model: &str,
    model_resp: ModelResponse,
) -> Result<ResolvedModel, BackendError> {
    let ver = model_resp.latest_version.ok_or_else(|| {
        BackendError::ModelUnavailable(format!("Model {model} has no published version"))
    })?;

    let schema = ver.openapi_schema.as_ref();

    let aspect_ratios = schema
        .and_then(|s| s.pointer("/components/schemas/Input/properties/aspect_ratio"))
        .and_then(|ar| {
            // Try direct enum first.
            if let Some(vals) = ar.get("enum").and_then(|e| e.as_array()) {
                return Some(
                    vals.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect::<Vec<_>>(),
                );
            }
            // Follow $ref (may be wrapped in allOf).
            let ref_path = ar
                .get("allOf")
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|o| o.get("$ref"))
                .and_then(|r| r.as_str())
                .or_else(|| ar.get("$ref").and_then(|r| r.as_str()));

            if let Some(ref_str) = ref_path {
                // "#/components/schemas/aspect_ratio" → "/components/schemas/aspect_ratio"
                let json_ptr = ref_str.trim_start_matches('#');
                if let Some(referenced) = schema?.pointer(json_ptr) {
                    if let Some(vals) = referenced.get("enum").and_then(|e| e.as_array()) {
                        return Some(
                            vals.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect::<Vec<_>>(),
                        );
                    }
                }
            }
            None
        });

    let has_output_format = schema
        .and_then(|s| s.pointer("/components/schemas/Input/properties/output_format"))
        .is_some();

    let has_input = |name: &str| {
        schema
            .and_then(|s| s.pointer(&format!("/components/schemas/Input/properties/{name}")))
            .is_some()
    };
    let steps_param = ["num_inference_steps", "steps"]
        .into_iter()
        .find(|n| has_input(n));

    Ok(ResolvedModel {
        version: ver.id,
        aspect_ratios,
        has_output_format,
        has_seed: has_input("seed"),
        steps_param,
    })
}

/// Pick the aspect_ratio string closest to width/height from the allowed values.
/// Ratios are expected as "W:H" strings. Returns "custom" if available, otherwise
/// the closest match by comparing w/h floats.
pub(super) fn best_aspect_ratio(width: u32, height: u32, allowed: &[String]) -> String {
    // If "custom" is available, use it so we can pass exact width/height.
    if allowed.iter().any(|r| r == "custom") {
        return "custom".into();
    }

    let target = width as f64 / height as f64;

    allowed
        .iter()
        .filter_map(|r| {
            let parts: Vec<&str> = r.split(':').collect();
            if parts.len() != 2 {
                return None;
            }
            let w: f64 = parts[0].parse().ok()?;
            let h: f64 = parts[1].parse().ok()?;
            Some((r.clone(), (w / h - target).abs()))
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
        .map(|(r, _)| r)
        .unwrap_or_else(|| "1:1".into())
}

fn build_input(req: &GenerationRequest, resolved: &ResolvedModel) -> serde_json::Value {
    let (prompt, width, height) = (&req.prompt, req.width, req.height);
    let mut input = match &resolved.aspect_ratios {
        Some(ratios) => {
            let ratio = best_aspect_ratio(width, height, ratios);
            if ratio == "custom" {
                serde_json::json!({
                    "prompt": prompt,
                    "aspect_ratio": "custom",
                    "width": width,
                    "height": height,
                })
            } else {
                // Model uses fixed ratios; don't send width/height.
                serde_json::json!({
                    "prompt": prompt,
                    "aspect_ratio": ratio,
                })
            }
        }
        None => {
            // No aspect_ratio param — send width/height directly.
            serde_json::json!({
                "prompt": prompt,
                "width": width,
                "height": height,
            })
        }
    };

    // If the model supports output_format, tell it what format/quality we want
    // so the API returns the right format directly (avoiding local re-encoding).
    if resolved.has_output_format {
        let map = input.as_object_mut().unwrap();
        match req.output_format {
            OutputFormat::Webp { quality } => {
                map.insert("output_format".into(), serde_json::json!("webp"));
                map.insert("output_quality".into(), serde_json::json!(quality as u32));
            }
            OutputFormat::Png => {
                map.insert("output_format".into(), serde_json::json!("png"));
            }
        }
    }

    // Seed and steps are only sent when the schema knows them; nothing is guessed.
    let map = input.as_object_mut().unwrap();
    if let Some(seed) = req.seed.filter(|_| resolved.has_seed) {
        map.insert("seed".into(), serde_json::json!(seed));
    }
    if let (Some(steps), Some(name)) = (req.steps, resolved.steps_param) {
        map.insert(name.into(), serde_json::json!(steps));
    }

    input
}

fn prediction_body(req: &GenerationRequest, resolved: &ResolvedModel) -> PredictionRequest {
    PredictionRequest {
        version: resolved.version.clone(),
        input: build_input(req, resolved),
    }
}

// ---------------------------------------------------------------------------
// Prediction status
// ---------------------------------------------------------------------------

fn extract_image_url(pred: &PredictionResponse) -> Result<String, BackendError> {
    let output = pred.output.as_ref().ok_or_else(|| {
        BackendError::InvalidResponse("Prediction succeeded but output is missing".into())
    })?;

    if let Some(url) = output.as_str() {
        return Ok(url.to_string());
    }
    if let Some(arr) = output.as_array() {
        if let Some(first) = arr.first().and_then(|v| v.as_str()) {
            return Ok(first.to_string());
        }
    }

    Err(BackendError::InvalidResponse(format!(
        "Unexpected output format: {output}"
    )))
}

fn job_status(pred: &PredictionResponse) -> Result<JobStatus, BackendError> {
    let error_detail = || {
        pred.error
            .as_ref()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    };
    Ok(match pred.status.as_str() {
        "succeeded" => JobStatus::Succeeded {
            output_url: extract_image_url(pred)?,
        },
        "failed" => JobStatus::Failed {
            message: error_detail(),
        },
        "canceled" => JobStatus::Cancelled {
            message: error_detail(),
        },
        "starting" => JobStatus::Queued,
        // "processing" and anything unknown: keep polling
        _ => JobStatus::Running,
    })
}

// ---------------------------------------------------------------------------
// Rate-limit / retry helper
// ---------------------------------------------------------------------------

/// Longest `Retry-After` imgen waits for; longer waits end the job with the provider's message.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(120);

/// Parse the `Retry-After` header (seconds) from a 429 response.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_RETRY_DELAY)
}

/// Execute a request builder, retrying on 429 with backoff.
pub(super) async fn send_with_retry(
    build_request: impl Fn() -> reqwest::RequestBuilder,
    context: &str,
) -> Result<reqwest::Response, BackendError> {
    for attempt in 0..=MAX_RETRIES {
        let resp = build_request()
            .send()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to {context}: {e}")))?;

        if resp.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(resp);
        }

        let delay = retry_after(resp.headers());
        // A long Retry-After means a used-up quota (e.g. a daily limit), not a short burst:
        // report it instead of sleeping for hours.
        if attempt == MAX_RETRIES || delay > MAX_RETRY_WAIT {
            let body = resp.text().await.unwrap_or_default();
            return Err(BackendError::RateLimited {
                retries: attempt,
                body,
            });
        }

        eprintln!(
            "Rate limited (429). Waiting {}s before retry ({}/{MAX_RETRIES})…",
            delay.as_secs(),
            attempt + 1
        );
        tokio::time::sleep(delay).await;
    }
    unreachable!()
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

pub struct ReplicateBackend {
    client: Client,
    token: String,
    models: Mutex<HashMap<String, ResolvedModel>>,
}

/// The token is never printed, not even through `{:?}`.
impl fmt::Debug for ReplicateBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicateBackend")
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl ReplicateBackend {
    pub fn new(client: Client, token: String) -> Self {
        Self {
            client,
            token,
            models: Mutex::new(HashMap::new()),
        }
    }

    async fn resolve_model(&self, model: &str) -> Result<ResolvedModel, BackendError> {
        if let Some(found) = self.models.lock().unwrap().get(model) {
            return Ok(found.clone());
        }

        let url = format!("{REPLICATE_API_BASE}/models/{model}");
        let resp = send_with_retry(
            || self.client.get(&url).bearer_auth(&self.token),
            &format!("fetch model info for {model}"),
        )
        .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(BackendError::ModelUnavailable(format!(
                "Failed to resolve model {model}: {status} {text}"
            )));
        }

        let model_resp: ModelResponse = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse model response: {e}"))
        })?;

        let resolved = resolve_from_response(model, model_resp)?;
        self.models
            .lock()
            .unwrap()
            .insert(model.to_string(), resolved.clone());
        Ok(resolved)
    }

    fn handle_from(pred: &PredictionResponse) -> Result<JobHandle, BackendError> {
        Ok(JobHandle {
            id: pred.id.clone(),
            status: job_status(pred)?,
            poll_hint: pred.urls.as_ref().map(|u| u.get.clone()),
        })
    }
}

impl ImageBackend for ReplicateBackend {
    fn name(&self) -> &'static str {
        "replicate"
    }

    fn locality(&self) -> Locality {
        Locality::Cloud
    }

    async fn capabilities(&self, model: &str) -> Result<Capabilities, BackendError> {
        Ok(self.resolve_model(model).await?.capabilities())
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        let resolved = self.resolve_model(&req.model).await?;

        eprintln!("Creating prediction for: \"{}\"", req.prompt);
        let body = prediction_body(req, &resolved);
        let url = format!("{REPLICATE_API_BASE}/predictions");

        let resp = send_with_retry(
            || self.client.post(&url).bearer_auth(&self.token).json(&body),
            "send prediction request",
        )
        .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(BackendError::Api {
                provider: "Replicate",
                status: status.as_u16(),
                message: text,
            });
        }

        let pred = resp.json::<PredictionResponse>().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse prediction response: {e}"))
        })?;
        eprintln!("Prediction {} created (status: {})", pred.id, pred.status);
        Self::handle_from(&pred)
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        let poll_url = handle
            .poll_hint
            .clone()
            .unwrap_or_else(|| format!("{REPLICATE_API_BASE}/predictions/{}", handle.id));

        let resp = send_with_retry(
            || self.client.get(&poll_url).bearer_auth(&self.token),
            "poll prediction",
        )
        .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(BackendError::Api {
                provider: "Replicate",
                status: status.as_u16(),
                message: format!("{text} (during polling)"),
            });
        }

        let pred: PredictionResponse = resp.json().await.map_err(|e| {
            BackendError::InvalidResponse(format!("Failed to parse poll response: {e}"))
        })?;
        job_status(&pred)
    }

    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError> {
        // The output URL is a delivery URL; the API token is deliberately not sent.
        let bytes = self
            .client
            .get(output_url)
            .send()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to download image: {e}")))?
            .bytes()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to read image bytes: {e}")))?;
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixtures() -> serde_json::Value {
        serde_json::from_str(include_str!("../../fixtures/replicate-requests.json")).unwrap()
    }

    #[test]
    fn fixture_jobs_produce_equivalent_provider_requests() {
        let fx = fixtures();
        for case in fx["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let model_key = case["model"].as_str().unwrap();
            let model_resp: ModelResponse = serde_json::from_value(serde_json::json!({
                "latest_version": fx["models"][model_key]
            }))
            .unwrap();
            let resolved = resolve_from_response(model_key, model_resp).unwrap();

            let job = &case["job"];
            let req = GenerationRequest {
                prompt: job["prompt"].as_str().unwrap().into(),
                model: model_key.into(),
                width: job["width"].as_u64().unwrap() as u32,
                height: job["height"].as_u64().unwrap() as u32,
                output_format: match job["webp"].as_f64() {
                    Some(q) => OutputFormat::Webp { quality: q as f32 },
                    None => OutputFormat::Png,
                },
                references: Vec::<PathBuf>::new(),
                seed: None,
                steps: None,
            };

            let body = serde_json::to_value(prediction_body(&req, &resolved)).unwrap();
            assert_eq!(body, case["expected"], "case: {name}");
        }
    }

    fn resolved_with(props: serde_json::Value) -> ResolvedModel {
        let model_resp: ModelResponse = serde_json::from_value(serde_json::json!({
            "latest_version": { "id": "v", "openapi_schema": { "components": { "schemas": {
                "Input": { "properties": props }
            } } } }
        }))
        .unwrap();
        resolve_from_response("o/m", model_resp).unwrap()
    }

    #[test]
    fn seed_and_steps_are_sent_only_when_the_schema_knows_them() {
        let mut req = GenerationRequest {
            prompt: "p".into(),
            model: "o/m".into(),
            width: 64,
            height: 64,
            output_format: OutputFormat::Png,
            references: vec![],
            seed: Some(7),
            steps: Some(20),
        };
        let known = resolved_with(serde_json::json!({
            "seed": {"type": "integer"}, "num_inference_steps": {"type": "integer"}
        }));
        let input = build_input(&req, &known);
        assert_eq!(input["seed"], 7);
        assert_eq!(input["num_inference_steps"], 20);

        let alt = resolved_with(serde_json::json!({ "steps": {"type": "integer"} }));
        let input = build_input(&req, &alt);
        assert_eq!(input["steps"], 20);
        assert!(input.get("seed").is_none());

        let unknown = resolved_with(serde_json::json!({ "width": {"type": "integer"} }));
        let input = build_input(&req, &unknown);
        assert!(input.get("seed").is_none() && input.get("steps").is_none());
        assert!(input.get("num_inference_steps").is_none());

        req.seed = None;
        req.steps = None;
        let input = build_input(&req, &known);
        assert!(input.get("seed").is_none() && input.get("num_inference_steps").is_none());
    }

    #[test]
    fn capabilities_reflect_model_schema() {
        let fx = fixtures();
        let model_resp: ModelResponse = serde_json::from_value(serde_json::json!({
            "latest_version": fx["models"]["ratio-custom"]
        }))
        .unwrap();
        let caps = resolve_from_response("o/m", model_resp)
            .unwrap()
            .capabilities();
        assert_eq!(caps.model_revision.as_deref(), Some("ver-ratio-custom"));
        assert_eq!(
            caps.aspect_ratios,
            Some(vec!["1:1".into(), "custom".into()])
        );
        assert!(caps.native_output_format);
        assert_eq!(caps.max_references, 0);
    }

    #[test]
    fn input_images_are_refused_with_the_reference_image_error() {
        let caps = Capabilities::default();
        let r = GenerationRequest {
            prompt: "p".into(),
            model: "o/m".into(),
            width: 64,
            height: 64,
            output_format: OutputFormat::Png,
            references: vec![PathBuf::from("photo.jpg")],
            seed: None,
            steps: None,
        };
        let err = crate::backend::validate_request("replicate", &r, &caps).unwrap_err();
        assert!(err.to_string().contains("reference images"), "{err}");
        assert!(err.to_string().contains("at most 0"), "{err}");
    }

    #[test]
    fn model_without_version_is_unavailable() {
        let err = resolve_from_response(
            "o/m",
            ModelResponse {
                latest_version: None,
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Model o/m has no published version");
    }

    fn pred(
        status: &str,
        output: Option<serde_json::Value>,
        error: Option<&str>,
    ) -> PredictionResponse {
        PredictionResponse {
            id: "p1".into(),
            status: status.into(),
            output,
            error: error.map(|e| serde_json::json!(e)),
            urls: None,
        }
    }

    #[test]
    fn prediction_status_mapping() {
        assert_eq!(
            job_status(&pred("starting", None, None)).unwrap(),
            JobStatus::Queued
        );
        assert_eq!(
            job_status(&pred("processing", None, None)).unwrap(),
            JobStatus::Running
        );
        assert_eq!(
            job_status(&pred(
                "succeeded",
                Some(serde_json::json!("https://x/y.png")),
                None
            ))
            .unwrap(),
            JobStatus::Succeeded {
                output_url: "https://x/y.png".into()
            }
        );
        assert_eq!(
            job_status(&pred(
                "succeeded",
                Some(serde_json::json!(["https://x/a.png", "b"])),
                None
            ))
            .unwrap(),
            JobStatus::Succeeded {
                output_url: "https://x/a.png".into()
            }
        );
        assert_eq!(
            job_status(&pred("failed", None, Some("oom"))).unwrap(),
            JobStatus::Failed {
                message: "\"oom\"".into()
            }
        );
        assert_eq!(
            job_status(&pred("canceled", None, None)).unwrap(),
            JobStatus::Cancelled {
                message: "unknown error".into()
            }
        );
    }

    #[test]
    fn malformed_success_output_is_an_error() {
        assert!(job_status(&pred("succeeded", None, None)).is_err());
        assert!(job_status(&pred("succeeded", Some(serde_json::json!({"a": 1})), None)).is_err());
    }

    #[test]
    fn token_is_not_exposed_by_debug_or_errors() {
        let secret = "r8_SECRET_TOKEN_VALUE";
        let backend = ReplicateBackend::new(Client::new(), secret.into());
        assert!(!format!("{backend:?}").contains(secret));

        let errors = [
            BackendError::Api {
                provider: "Replicate",
                status: 401,
                message: "unauthorized".into(),
            },
            BackendError::RateLimited {
                retries: 5,
                body: String::new(),
            },
            BackendError::ModelUnavailable("x".into()),
        ];
        for e in errors {
            assert!(!format!("{e} {e:?}").contains(secret));
        }
    }

    #[test]
    fn prediction_body_contains_no_credentials() {
        let fx = fixtures();
        let model_resp: ModelResponse = serde_json::from_value(serde_json::json!({
            "latest_version": fx["models"]["ratio-enum"]
        }))
        .unwrap();
        let resolved = resolve_from_response("o/m", model_resp).unwrap();
        let req = GenerationRequest {
            prompt: "p".into(),
            model: "o/m".into(),
            width: 1,
            height: 1,
            output_format: OutputFormat::Png,
            references: vec![],
            seed: None,
            steps: None,
        };
        let body = serde_json::to_string(&prediction_body(&req, &resolved)).unwrap();
        assert!(!body.to_lowercase().contains("token"));
        assert!(!body.to_lowercase().contains("authorization"));
    }
}
