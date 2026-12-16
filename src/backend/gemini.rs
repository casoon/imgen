//! Gemini adapter (Nano Banana): the Interactions API with an AI Studio key.
//!
//! The call is synchronous: `submit` waits for the finished image, keeps the decoded bytes in
//! memory and reports the job as succeeded with a `gemini-inline:<id>` pseudo-URL that
//! `fetch_output` resolves. Gemini is always asked for PNG, so `native_output_format` is
//! `false`: a WebP request is converted locally by `output::save_image`.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context as _;
use base64::Engine;
use reqwest::Client;
use serde::Deserialize;

use super::replicate::{best_aspect_ratio, send_with_retry};
use super::{BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus};

/// Model a Gemini job uses when neither the job nor `--model` names one.
pub const DEFAULT_MODEL: &str = "gemini-nano-banana-3";

const API_URL: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
const API_REVISION: &str = "2026-05-20";
/// Input images per request ("up to 14 reference images", docs of the Nano Banana models:
/// https://aistudio.google.com/docs/image-generation).
const MAX_INPUT_IMAGES: usize = 14;
const INLINE_PREFIX: &str = "gemini-inline:";

// ---------------------------------------------------------------------------
// Model table
// ---------------------------------------------------------------------------

/// Image size tiers: the `image_size` value and its pixel edge.
const TIERS: [(&str, u32); 4] = [("1K", 1024), ("2K", 2048), ("4K", 4096), ("8K", 8192)];

/// Aspect ratios every model accepts. The lists here come from a docs summary and were not
/// verified verbatim against the API reference.
const BASE_RATIOS: [&str; 10] = [
    "1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
];
/// Extra ratios of the newer models (same caveat as `BASE_RATIOS`).
const WIDE_RATIOS: [&str; 4] = ["1:4", "4:1", "1:8", "8:1"];

struct ModelInfo {
    id: &'static str,
    /// Number of tiers from `TIERS` the model offers (0: no `image_size` field).
    tiers: usize,
    wide_ratios: bool,
}

const MODELS: [ModelInfo; 6] = [
    ModelInfo {
        id: "gemini-nano-banana-3",
        tiers: 4,
        wide_ratios: true,
    },
    ModelInfo {
        id: "gemini-nano-banana-2.1",
        tiers: 3,
        wide_ratios: true,
    },
    ModelInfo {
        id: "gemini-3.1-flash-image",
        tiers: 3,
        wide_ratios: true,
    },
    ModelInfo {
        id: "gemini-3-pro-image",
        tiers: 3,
        wide_ratios: false,
    },
    ModelInfo {
        id: "gemini-3.1-flash-lite-image",
        tiers: 2,
        wide_ratios: false,
    },
    ModelInfo {
        id: "gemini-2.5-flash-image",
        tiers: 0,
        wide_ratios: false,
    },
];

fn model_info(model: &str) -> Result<&'static ModelInfo, BackendError> {
    MODELS.iter().find(|m| m.id == model).ok_or_else(|| {
        let known: Vec<&str> = MODELS.iter().map(|m| m.id).collect();
        BackendError::ModelUnavailable(format!(
            "Unknown Gemini model {model}; known models: {}",
            known.join(", ")
        ))
    })
}

impl ModelInfo {
    fn aspect_ratios(&self) -> Vec<String> {
        let wide: &[&str] = if self.wide_ratios { &WIDE_RATIOS } else { &[] };
        BASE_RATIOS
            .iter()
            .chain(wide)
            .map(|r| (*r).to_string())
            .collect()
    }

    /// Smallest tier covering the longer edge, capped at the model's largest tier.
    fn image_size(&self, width: u32, height: u32) -> Option<&'static str> {
        let tiers = &TIERS[..self.tiers];
        let edge = width.max(height);
        tiers
            .iter()
            .find(|(_, px)| *px >= edge)
            .or(tiers.last())
            .map(|(name, _)| *name)
    }
}

// ---------------------------------------------------------------------------
// Request and response (pure)
// ---------------------------------------------------------------------------

/// An input photo ready to upload: JPEG, PNG or WebP bytes and their MIME type.
#[derive(Debug)]
pub(crate) struct InputImage {
    pub mime: &'static str,
    pub data: Vec<u8>,
}

/// The bytes to upload and their MIME type: JPEG, PNG and WebP as they are, anything else as PNG.
pub(crate) fn prepare_input(bytes: Vec<u8>) -> anyhow::Result<(Vec<u8>, &'static str, u32, u32)> {
    let mime = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Jpeg) => Some("image/jpeg"),
        Ok(image::ImageFormat::Png) => Some("image/png"),
        Ok(image::ImageFormat::WebP) => Some("image/webp"),
        _ => None,
    };
    if let Some(mime) = mime {
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()?
            .into_dimensions()
            .context("Failed to read the image size")?;
        return Ok((bytes, mime, w, h));
    }
    let img = image::load_from_memory(&bytes).context("Failed to decode the image")?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .context("Failed to re-encode the image as PNG")?;
    Ok((png, "image/png", img.width(), img.height()))
}

/// Read and normalise the input photos (size-limited like project references).
fn load_inputs(paths: &[std::path::PathBuf]) -> Result<Vec<InputImage>, BackendError> {
    paths
        .iter()
        .map(|path: &std::path::PathBuf| {
            let load = || -> anyhow::Result<InputImage> {
                let bytes = crate::fsguard::read_limited(path, crate::fsguard::MAX_REFERENCE_BYTES)
                    .map_err(|e| anyhow::anyhow!("{e}"))
                    .with_context(|| format!("Failed to read {}", path.display()))?;
                let (data, mime, _, _) = prepare_input(bytes)
                    .with_context(|| format!("{} is not a usable image", path.display()))?;
                Ok(InputImage { mime, data })
            };
            load().map_err(|e| BackendError::ResourceLimit(format!("{e:#}")))
        })
        .collect()
}

fn request_body(
    req: &GenerationRequest,
    info: &ModelInfo,
    images: &[InputImage],
) -> serde_json::Value {
    let ratio = best_aspect_ratio(req.width, req.height, &info.aspect_ratios());
    let mut format = serde_json::json!({
        "type": "image",
        "mime_type": "image/png",
        "aspect_ratio": ratio,
    });
    if let Some(size) = info.image_size(req.width, req.height) {
        format["image_size"] = size.into();
    }
    // Photos first, then the instruction; without photos the plain prompt string.
    let input = if images.is_empty() {
        serde_json::json!(req.prompt)
    } else {
        let mut parts: Vec<serde_json::Value> = images
            .iter()
            .map(|i| {
                serde_json::json!({
                    "type": "image",
                    "mime_type": i.mime,
                    "data": base64::engine::general_purpose::STANDARD.encode(&i.data),
                })
            })
            .collect();
        parts.push(serde_json::json!({"type": "text", "text": req.prompt}));
        parts.into()
    };
    serde_json::json!({
        "model": req.model,
        "input": input,
        "response_format": format,
    })
}

#[derive(Debug, Deserialize)]
struct Interaction {
    #[serde(default)]
    id: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    errors: Vec<ApiIssue>,
}

#[derive(Debug, Deserialize)]
struct Step {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    content: Vec<Content>,
}

#[derive(Debug, Deserialize)]
struct Content {
    #[serde(rename = "type", default)]
    kind: String,
    data: Option<String>,
    uri: Option<String>,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiIssue {
    code: Option<serde_json::Value>,
    message: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Image(Vec<u8>),
    Failed(String),
}

fn parse_interaction(body: &str) -> Result<(String, Outcome), BackendError> {
    let (id, result) = parse_images(body)?;
    let outcome = match result {
        Ok(mut images) => Outcome::Image(images.remove(0)),
        Err(message) => Outcome::Failed(message),
    };
    Ok((id, outcome))
}

/// The images of a finished interaction, or why there are none.
type Images = Result<Vec<Vec<u8>>, String>;

/// One media item of the model's output: inline bytes or a hosted file (`delivery: "uri"`).
#[derive(Debug, PartialEq)]
enum Media {
    Bytes(Vec<u8>),
    Uri(String),
}

/// All images of the model's output, in order; `Err` carries the failure message (never an
/// empty `Ok`).
fn parse_images(body: &str) -> Result<(String, Images), BackendError> {
    let (id, result) = parse_media(body, "image")?;
    let result = result.and_then(|media| {
        let images: Vec<Vec<u8>> = media
            .into_iter()
            .filter_map(|m| match m {
                Media::Bytes(b) => Some(b),
                Media::Uri(_) => None,
            })
            .collect();
        if images.is_empty() {
            Err("no image in the response (possibly blocked)".into())
        } else {
            Ok(images)
        }
    });
    Ok((id, result))
}

/// All output items of content type `wanted` (`image`, `video`), in order; `Err` carries the
/// failure message (never an empty `Ok`).
fn parse_media(
    body: &str,
    wanted: &str,
) -> Result<(String, Result<Vec<Media>, String>), BackendError> {
    let interaction: Interaction = serde_json::from_str(body).map_err(|e| {
        BackendError::InvalidResponse(format!("Failed to parse Gemini response: {e}"))
    })?;

    let outputs = || {
        interaction
            .steps
            .iter()
            .filter(|s| s.kind == "model_output")
            .flat_map(|s| &s.content)
    };

    let mut notes: Vec<String> = interaction
        .errors
        .iter()
        .map(|e| match (&e.code, &e.message) {
            (Some(c), Some(m)) => format!("{}: {m}", c.as_str().unwrap_or(&c.to_string())),
            (None, Some(m)) => m.clone(),
            (Some(c), None) => c.to_string(),
            (None, None) => "unknown error".into(),
        })
        .collect();
    notes.extend(
        outputs()
            .filter(|c| c.kind == "text")
            .filter_map(|c| c.text.clone()),
    );

    let media = outputs()
        .filter(|c| c.kind == wanted)
        .filter_map(|c| match (&c.data, &c.uri) {
            (Some(data), _) => Some(
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map(Media::Bytes)
                    .map_err(|e| {
                        BackendError::InvalidResponse(format!(
                            "Invalid base64 {wanted} data from Gemini: {e}"
                        ))
                    }),
            ),
            (None, Some(uri)) => Some(Ok(Media::Uri(uri.clone()))),
            (None, None) => None,
        })
        .collect::<Result<Vec<_>, _>>();

    let result = if interaction.status != "completed" {
        notes.insert(0, format!("status {}", interaction.status));
        Err(notes.join("; "))
    } else {
        let media = media?;
        if media.is_empty() {
            notes.insert(0, format!("no {wanted} in the response (possibly blocked)"));
            Err(notes.join("; "))
        } else {
            Ok(media)
        }
    };
    Ok((interaction.id, result))
}

/// Request body of the layer split: the source image and the instruction in one input.
fn decompose_body(
    image: &[u8],
    mime: &str,
    prompt: &str,
    aspect_ratio: &str,
    image_size: &str,
) -> serde_json::Value {
    serde_json::json!({
        "model": DEFAULT_MODEL,
        "input": [
            {
                "type": "image",
                "mime_type": mime,
                "data": base64::engine::general_purpose::STANDARD.encode(image),
            },
            {"type": "text", "text": prompt},
        ],
        // No `background` here: it would make the background layer transparent too.
        "response_format": {
            "type": "image",
            "mime_type": "image/png",
            "aspect_ratio": aspect_ratio,
            "image_size": image_size,
        },
        "generation_config": {"thinking_level": "high"},
    })
}

/// The aspect ratio of the layer-split model closest to `width`:`height`.
pub fn decompose_aspect_ratio(width: u32, height: u32) -> String {
    let ratios = model_info(DEFAULT_MODEL)
        .expect("the default model is in the table")
        .aspect_ratios();
    best_aspect_ratio(width, height, &ratios)
}

// ---------------------------------------------------------------------------
// Video (Omni Flash, same Interactions API)
// ---------------------------------------------------------------------------

/// Model `imgen video` uses with Gemini.
pub const VIDEO_MODEL: &str = "gemini-omni-1.2-flash";
pub const VIDEO_RESOLUTIONS: [&str; 4] = ["360p", "720p", "1080p", "4k"];
pub const VIDEO_RATIOS: [&str; 2] = ["16:9", "9:16"];
pub const VIDEO_MIN_S: u32 = 3;
pub const VIDEO_MAX_S: u32 = 15;
/// With a start and an end image the model only accepts up to this many seconds.
pub const VIDEO_TWO_IMAGE_MAX_S: u32 = 10;

/// USD per second of video by resolution; from the Gemini pricing page as of 2026-12-16
/// (720p is listed as about 0.07).
pub fn video_price_per_second(resolution: &str) -> Option<f64> {
    match resolution {
        "360p" => Some(0.023),
        "720p" => Some(0.07),
        "1080p" => Some(0.104),
        "4k" => Some(0.209),
        _ => None,
    }
}

const API_ROOT: &str = "https://generativelanguage.googleapis.com/v1beta";
const FILE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const FILE_POLL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_REDIRECTS: usize = 5;

/// An input image of a video request.
#[derive(Debug, Clone)]
pub struct VideoImage {
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// A validated video request. `images` is the start image, then the end image.
#[derive(Debug)]
pub struct VideoRequest<'a> {
    pub model: &'a str,
    pub prompt: &'a str,
    pub images: &'a [VideoImage],
    pub aspect_ratio: &'a str,
    pub resolution: &'a str,
    pub duration_s: u32,
}

/// Request body of a video. Large videos are delivered as a hosted file (`delivery: "uri"`)
/// instead of inline base64.
fn video_body(req: &VideoRequest) -> serde_json::Value {
    let input = if req.images.is_empty() {
        serde_json::Value::String(req.prompt.to_string())
    } else {
        let mut parts: Vec<serde_json::Value> = req
            .images
            .iter()
            .map(|img| {
                serde_json::json!({
                    "type": "image",
                    "mime_type": img.mime,
                    "data": base64::engine::general_purpose::STANDARD.encode(&img.bytes),
                })
            })
            .collect();
        parts.push(serde_json::json!({"type": "text", "text": req.prompt}));
        serde_json::Value::Array(parts)
    };
    serde_json::json!({
        "model": req.model,
        "input": input,
        "response_format": {
            "type": "video",
            "aspect_ratio": req.aspect_ratio,
            "resolution": req.resolution,
            "duration": format!("{}s", req.duration_s),
            "delivery": "uri",
        },
    })
}

/// The video of a finished interaction: inline bytes or a hosted file; `Err` carries why not.
fn parse_video(body: &str) -> Result<(String, Result<Media, String>), BackendError> {
    let (id, result) = parse_media(body, "video")?;
    Ok((id, result.map(|mut media| media.remove(0))))
}

/// The file id of a Gemini file URI (`https://generativelanguage.googleapis.com/v1beta/files/ID:download?alt=media`);
/// `None` for any other host, so the key is never sent elsewhere.
fn file_id(uri: &str) -> Option<String> {
    let url = reqwest::Url::parse(uri).ok()?;
    if url.scheme() != "https" || url.host_str() != Some("generativelanguage.googleapis.com") {
        return None;
    }
    let rest = url.path().split("/files/").nth(1)?;
    let id = rest.split(':').next()?.trim_matches('/');
    (!id.is_empty()).then(|| id.to_string())
}

#[derive(Debug, PartialEq)]
enum FileState {
    Ready,
    Processing,
    Failed,
}

/// `state` of a file resource; a missing state counts as ready.
fn parse_file_state(body: &str) -> Result<FileState, BackendError> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        BackendError::InvalidResponse(format!("Failed to parse Gemini file status: {e}"))
    })?;
    Ok(match v.get("state").and_then(serde_json::Value::as_str) {
        Some("FAILED") => FileState::Failed,
        Some("ACTIVE") | None => FileState::Ready,
        Some(_) => FileState::Processing,
    })
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

pub struct GeminiBackend {
    client: Client,
    key: String,
    /// Decoded images by interaction id, until `fetch_output` takes them.
    images: Mutex<HashMap<String, Vec<u8>>>,
}

/// The key is never printed, not even through `{:?}`.
impl fmt::Debug for GeminiBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiBackend")
            .field("key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl GeminiBackend {
    /// `client` must allow long requests: the call is synchronous and 4K images take minutes.
    pub fn new(client: Client, key: String) -> Self {
        Self {
            client,
            key,
            images: Mutex::new(HashMap::new()),
        }
    }
}

impl GeminiBackend {
    /// Split `image` into layers with `DEFAULT_MODEL`: the returned PNGs are in the model's
    /// order (the background first).
    pub async fn decompose(
        &self,
        image: &[u8],
        mime: &str,
        prompt: &str,
        aspect_ratio: &str,
        image_size: &str,
    ) -> Result<Vec<Vec<u8>>, BackendError> {
        let body = decompose_body(image, mime, prompt, aspect_ratio, image_size);
        let resp = send_with_retry(
            || {
                self.client
                    .post(API_URL)
                    .header("x-goog-api-key", &self.key)
                    .header("Api-Revision", API_REVISION)
                    .json(&body)
            },
            "send Gemini request",
        )
        .await?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to read Gemini response: {e}")))?;
        if !status.is_success() {
            return Err(BackendError::Api {
                provider: "Gemini",
                status: status.as_u16(),
                message: text,
            });
        }

        let (id, result) = parse_images(&text)?;
        result.map_err(|message| BackendError::JobFailed {
            job_id: id,
            state: "failed",
            detail: message,
        })
    }
}

impl GeminiBackend {
    /// Generate a video and return the MP4 bytes. The call waits for the finished video (it can
    /// take minutes); a hosted file is polled until active and downloaded with the key as a
    /// header. `self.client` must not follow redirects on its own and must allow long requests.
    pub async fn generate_video(&self, req: &VideoRequest<'_>) -> Result<Vec<u8>, BackendError> {
        let body = video_body(req);
        let resp = send_with_retry(
            || {
                self.client
                    .post(API_URL)
                    .header("x-goog-api-key", &self.key)
                    .header("Api-Revision", API_REVISION)
                    .json(&body)
            },
            "send Gemini request",
        )
        .await?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to read Gemini response: {e}")))?;
        if !status.is_success() {
            return Err(BackendError::Api {
                provider: "Gemini",
                status: status.as_u16(),
                message: text,
            });
        }

        let (id, result) = parse_video(&text)?;
        let media = result.map_err(|message| BackendError::JobFailed {
            job_id: id.clone(),
            state: "failed",
            detail: message,
        })?;
        match media {
            Media::Bytes(bytes) => Ok(bytes),
            Media::Uri(uri) => self.download_file(&uri).await,
        }
    }

    async fn download_file(&self, uri: &str) -> Result<Vec<u8>, BackendError> {
        let id = file_id(uri).ok_or_else(|| {
            BackendError::InvalidResponse("Gemini returned an unexpected video file address".into())
        })?;

        eprintln!("Waiting for the hosted video file…");
        let status_url = format!("{API_ROOT}/files/{id}");
        let start = std::time::Instant::now();
        loop {
            let resp = send_with_retry(
                || {
                    self.client
                        .get(&status_url)
                        .header("x-goog-api-key", &self.key)
                },
                "poll Gemini file",
            )
            .await?;
            let status = resp.status();
            let text = resp.text().await.map_err(|e| {
                BackendError::Transport(format!("Failed to read Gemini file status: {e}"))
            })?;
            if !status.is_success() {
                return Err(BackendError::Api {
                    provider: "Gemini",
                    status: status.as_u16(),
                    message: text,
                });
            }
            match parse_file_state(&text)? {
                FileState::Ready => break,
                FileState::Failed => {
                    return Err(BackendError::JobFailed {
                        job_id: id,
                        state: "failed",
                        detail: "the hosted video file failed to process".into(),
                    })
                }
                FileState::Processing => {}
            }
            if start.elapsed() > FILE_POLL_TIMEOUT {
                return Err(BackendError::Timeout {
                    job_id: id,
                    seconds: FILE_POLL_TIMEOUT.as_secs(),
                });
            }
            tokio::time::sleep(FILE_POLL_INTERVAL).await;
        }

        eprintln!("Downloading video…");
        // The key goes in a header to the first (Google) address only; redirects are followed by
        // hand so it is never sent to another host.
        let mut url = format!("{API_ROOT}/files/{id}:download?alt=media");
        let mut with_key = true;
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self.client.get(&url);
            if with_key {
                request = request.header("x-goog-api-key", &self.key);
            }
            let resp = request
                .send()
                .await
                .map_err(|e| BackendError::Transport(format!("Failed to download video: {e}")))?;
            let status = resp.status();
            if status.is_redirection() {
                let location = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        BackendError::InvalidResponse("Redirect without a Location header".into())
                    })?;
                url = reqwest::Url::parse(&url)
                    .and_then(|base| base.join(location))
                    .map_err(|e| BackendError::InvalidResponse(format!("Bad redirect: {e}")))?
                    .to_string();
                with_key = false;
                continue;
            }
            if !status.is_success() {
                return Err(BackendError::Api {
                    provider: "Gemini",
                    status: status.as_u16(),
                    message: "video download failed".into(),
                });
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| BackendError::Transport(format!("Failed to read video bytes: {e}")))?;
            return Ok(bytes.to_vec());
        }
        Err(BackendError::Transport(
            "Too many redirects while downloading the video".into(),
        ))
    }
}

impl ImageBackend for GeminiBackend {
    fn name(&self) -> &'static str {
        "gemini"
    }

    async fn capabilities(&self, model: &str) -> Result<Capabilities, BackendError> {
        let info = model_info(model)?;
        Ok(Capabilities {
            model_revision: None,
            aspect_ratios: Some(info.aspect_ratios()),
            // Always PNG: WebP is converted locally.
            native_output_format: false,
            max_references: MAX_INPUT_IMAGES,
        })
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        let info = model_info(&req.model)?;
        let images = load_inputs(&req.references)?;
        let body = request_body(req, info, &images);

        if !images.is_empty() {
            eprintln!(
                "Uploading {} input image(s) to Google Gemini.",
                images.len()
            );
        }
        eprintln!("Generating with Gemini: \"{}\"", req.prompt);
        let resp = send_with_retry(
            || {
                self.client
                    .post(API_URL)
                    .header("x-goog-api-key", &self.key)
                    .header("Api-Revision", API_REVISION)
                    .json(&body)
            },
            "send Gemini request",
        )
        .await?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| BackendError::Transport(format!("Failed to read Gemini response: {e}")))?;
        if !status.is_success() {
            return Err(BackendError::Api {
                provider: "Gemini",
                status: status.as_u16(),
                message: text,
            });
        }

        let (id, outcome) = parse_interaction(&text)?;
        let status = match outcome {
            Outcome::Image(bytes) => {
                self.images.lock().unwrap().insert(id.clone(), bytes);
                JobStatus::Succeeded {
                    output_url: format!("{INLINE_PREFIX}{id}"),
                }
            }
            Outcome::Failed(message) => JobStatus::Failed { message },
        };
        Ok(JobHandle {
            id,
            status,
            poll_hint: None,
        })
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        Ok(handle.status.clone())
    }

    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError> {
        let id = output_url.strip_prefix(INLINE_PREFIX).unwrap_or(output_url);
        self.images.lock().unwrap().remove(id).ok_or_else(|| {
            BackendError::InvalidResponse(format!("No Gemini image stored for {output_url}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::OutputFormat;

    // 1x1 transparent PNG.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAwS2OUAAAAABJRU5ErkJggg==";

    fn req(model: &str, width: u32, height: u32) -> GenerationRequest {
        GenerationRequest {
            prompt: "a cat".into(),
            model: model.into(),
            width,
            height,
            output_format: OutputFormat::Png,
            references: vec![],
            seed: Some(1),
            steps: Some(10),
        }
    }

    fn body(model: &str, width: u32, height: u32) -> serde_json::Value {
        request_body(&req(model, width, height), model_info(model).unwrap(), &[])
    }

    #[test]
    fn body_with_input_images_sends_images_first_then_the_prompt() {
        let model = DEFAULT_MODEL;
        let images = [
            InputImage {
                mime: "image/jpeg",
                data: vec![1, 2, 3],
            },
            InputImage {
                mime: "image/png",
                data: vec![4],
            },
        ];
        let b = request_body(&req(model, 1024, 768), model_info(model).unwrap(), &images);
        let input = b["input"].as_array().unwrap();
        assert_eq!(input.len(), 3);
        assert_eq!(input[0]["type"], "image");
        assert_eq!(input[0]["mime_type"], "image/jpeg");
        assert_eq!(input[0]["data"], "AQID");
        assert_eq!(input[1]["mime_type"], "image/png");
        assert_eq!(
            input[2],
            serde_json::json!({"type": "text", "text": "a cat"})
        );
        assert_eq!(b["response_format"]["aspect_ratio"], "4:3");
    }

    #[test]
    fn load_inputs_normalises_photos_and_names_unreadable_ones() {
        let dir = crate::models::testutil::TempDir::new();
        let png = dir.path().join("a.png");
        std::fs::write(
            &png,
            base64::engine::general_purpose::STANDARD
                .decode(PNG_B64)
                .unwrap(),
        )
        .unwrap();
        let loaded = load_inputs(&[png]).unwrap();
        assert_eq!(loaded[0].mime, "image/png");
        let err = load_inputs(&[dir.path().join("missing.png")]).unwrap_err();
        assert!(err.to_string().contains("missing.png"), "{err}");
    }

    #[test]
    fn body_for_common_sizes() {
        let b = body(DEFAULT_MODEL, 1024, 768);
        assert_eq!(b["model"], DEFAULT_MODEL);
        assert_eq!(b["input"], "a cat");
        assert_eq!(b["response_format"]["type"], "image");
        assert_eq!(b["response_format"]["mime_type"], "image/png");
        assert_eq!(b["response_format"]["aspect_ratio"], "4:3");
        assert_eq!(b["response_format"]["image_size"], "1K");
        assert!(b.get("seed").is_none() && b.get("steps").is_none());

        let b = body(DEFAULT_MODEL, 1920, 1080);
        assert_eq!(b["response_format"]["aspect_ratio"], "16:9");
        assert_eq!(b["response_format"]["image_size"], "2K");
    }

    #[test]
    fn size_is_capped_and_optional() {
        let b = body("gemini-nano-banana-2.1", 10000, 10000);
        assert_eq!(b["response_format"]["image_size"], "4K");
        let b = body(DEFAULT_MODEL, 8000, 8000);
        assert_eq!(b["response_format"]["image_size"], "8K");
        let b = body("gemini-3.1-flash-lite-image", 4096, 4096);
        assert_eq!(b["response_format"]["image_size"], "2K");
        let b = body("gemini-2.5-flash-image", 4096, 4096);
        assert!(b["response_format"].get("image_size").is_none());
    }

    #[test]
    fn wide_ratios_only_on_newer_models() {
        let wide = body(DEFAULT_MODEL, 4000, 1000);
        assert_eq!(wide["response_format"]["aspect_ratio"], "4:1");
        let narrow = body("gemini-3-pro-image", 4000, 1000);
        assert_eq!(narrow["response_format"]["aspect_ratio"], "21:9");
    }

    fn interaction(status: &str, steps: serde_json::Value, errors: serde_json::Value) -> String {
        serde_json::json!({"id": "i1", "status": status, "steps": steps, "errors": errors})
            .to_string()
    }

    #[test]
    fn parses_image_and_skips_thoughts() {
        let json = interaction(
            "completed",
            serde_json::json!([
                {"type": "thought", "content": [{"type": "image", "data": "AAAA", "mime_type": "image/png"}]},
                {"type": "model_output", "content": [
                    {"type": "text", "text": "here"},
                    {"type": "image", "data": PNG_B64, "mime_type": "image/png"}
                ]}
            ]),
            serde_json::json!([]),
        );
        let (id, outcome) = parse_interaction(&json).unwrap();
        assert_eq!(id, "i1");
        match outcome {
            Outcome::Image(bytes) => assert_eq!(&bytes[..4], b"\x89PNG"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn failed_status_and_missing_image_become_failed() {
        let json = interaction(
            "failed",
            serde_json::json!([]),
            serde_json::json!([{"code": "bad", "message": "boom"}]),
        );
        let (_, outcome) = parse_interaction(&json).unwrap();
        match outcome {
            Outcome::Failed(m) => assert!(m.contains("failed") && m.contains("boom"), "{m}"),
            other => panic!("{other:?}"),
        }

        let json = interaction(
            "completed",
            serde_json::json!([{"type": "model_output", "content": [{"type": "text", "text": "I cannot"}]}]),
            serde_json::json!([]),
        );
        let (_, outcome) = parse_interaction(&json).unwrap();
        match outcome {
            Outcome::Failed(m) => assert!(m.contains("no image") && m.contains("I cannot"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn errors_field_may_be_absent() {
        let (_, outcome) = parse_interaction(r#"{"id":"i","status":"cancelled"}"#).unwrap();
        assert!(matches!(outcome, Outcome::Failed(_)));
    }

    #[test]
    fn decompose_body_has_image_prompt_and_thinking() {
        let b = decompose_body(&[1, 2, 3], "image/jpeg", "split", "16:9", "2K");
        assert_eq!(b["model"], DEFAULT_MODEL);
        assert_eq!(b["input"][0]["type"], "image");
        assert_eq!(b["input"][0]["mime_type"], "image/jpeg");
        assert_eq!(b["input"][0]["data"], "AQID");
        assert_eq!(b["input"][1]["type"], "text");
        assert_eq!(b["input"][1]["text"], "split");
        assert_eq!(b["response_format"]["aspect_ratio"], "16:9");
        assert_eq!(b["response_format"]["image_size"], "2K");
        assert_eq!(b["response_format"]["mime_type"], "image/png");
        assert!(b["response_format"].get("background").is_none());
        assert_eq!(b["generation_config"]["thinking_level"], "high");
        assert_eq!(decompose_aspect_ratio(1920, 1080), "16:9");
    }

    #[test]
    fn parses_all_images_in_order() {
        let json = interaction(
            "completed",
            serde_json::json!([
                {"type": "model_output", "content": [
                    {"type": "image", "data": "AQID"},
                    {"type": "text", "text": "x"}
                ]},
                {"type": "thought", "content": [{"type": "image", "data": "BwgJ"}]},
                {"type": "model_output", "content": [{"type": "image", "data": "BAUG"}]}
            ]),
            serde_json::json!([]),
        );
        let (_, result) = parse_images(&json).unwrap();
        assert_eq!(result.unwrap(), vec![vec![1, 2, 3], vec![4, 5, 6]]);
        // The single-image path takes the first one.
        match parse_interaction(&json).unwrap().1 {
            Outcome::Image(bytes) => assert_eq!(bytes, vec![1, 2, 3]),
            other => panic!("{other:?}"),
        }

        let json = interaction("completed", serde_json::json!([]), serde_json::json!([]));
        assert!(parse_images(&json).unwrap().1.is_err());
    }

    #[tokio::test]
    async fn unknown_model_is_unavailable_and_known_has_caps() {
        let backend = GeminiBackend::new(Client::new(), "k".into());
        let err = backend.capabilities("nope").await.unwrap_err();
        match err {
            BackendError::ModelUnavailable(m) => assert!(m.contains(DEFAULT_MODEL), "{m}"),
            other => panic!("{other:?}"),
        }
        let caps = backend.capabilities(DEFAULT_MODEL).await.unwrap();
        assert!(!caps.native_output_format);
        assert_eq!(caps.max_references, 14);
        assert!(caps.model_revision.is_none());
        assert!(caps.aspect_ratios.unwrap().contains(&"8:1".to_string()));
    }

    #[tokio::test]
    async fn stored_image_is_fetched_once() {
        let backend = GeminiBackend::new(Client::new(), "k".into());
        backend
            .images
            .lock()
            .unwrap()
            .insert("i1".into(), vec![1, 2]);
        assert_eq!(
            backend.fetch_output("gemini-inline:i1").await.unwrap(),
            vec![1, 2]
        );
        assert!(backend.fetch_output("gemini-inline:i1").await.is_err());
    }

    #[test]
    fn key_is_not_exposed_by_debug() {
        let secret = "AIza_SECRET_KEY_VALUE";
        let backend = GeminiBackend::new(Client::new(), secret.into());
        assert!(!format!("{backend:?}").contains(secret));
    }

    fn video_req<'a>(images: &'a [VideoImage]) -> VideoRequest<'a> {
        VideoRequest {
            model: VIDEO_MODEL,
            prompt: "waves",
            images,
            aspect_ratio: "16:9",
            resolution: "720p",
            duration_s: 8,
        }
    }

    #[test]
    fn video_body_text_only_has_a_string_input() {
        let b = video_body(&video_req(&[]));
        assert_eq!(b["model"], VIDEO_MODEL);
        assert_eq!(b["input"], "waves");
        assert_eq!(b["response_format"]["type"], "video");
        assert_eq!(b["response_format"]["aspect_ratio"], "16:9");
        assert_eq!(b["response_format"]["resolution"], "720p");
        assert_eq!(b["response_format"]["duration"], "8s");
        assert_eq!(b["response_format"]["delivery"], "uri");
    }

    #[test]
    fn video_body_with_images_lists_them_before_the_text() {
        let imgs = [
            VideoImage {
                mime: "image/png".into(),
                bytes: vec![1, 2, 3],
            },
            VideoImage {
                mime: "image/jpeg".into(),
                bytes: vec![4, 5, 6],
            },
        ];
        let b = video_body(&video_req(&imgs));
        let input = b["input"].as_array().unwrap();
        assert_eq!(input.len(), 3);
        assert_eq!(input[0]["type"], "image");
        assert_eq!(input[0]["mime_type"], "image/png");
        assert_eq!(input[0]["data"], "AQID");
        assert_eq!(input[1]["mime_type"], "image/jpeg");
        assert_eq!(
            input[2],
            serde_json::json!({"type": "text", "text": "waves"})
        );
    }

    #[test]
    fn parses_inline_and_hosted_video() {
        let json = interaction(
            "completed",
            serde_json::json!([{"type": "model_output", "content": [
                {"type": "text", "text": "x"},
                {"type": "video", "mime_type": "video/mp4", "data": "AQID"}
            ]}]),
            serde_json::json!([]),
        );
        let (id, media) = parse_video(&json).unwrap();
        assert_eq!(id, "i1");
        assert_eq!(media.unwrap(), Media::Bytes(vec![1, 2, 3]));

        let uri =
            "https://generativelanguage.googleapis.com/v1beta/files/abc123:download?alt=media";
        let json = interaction(
            "completed",
            serde_json::json!([{"type": "model_output", "content": [
                {"type": "video", "mime_type": "video/mp4", "uri": uri}
            ]}]),
            serde_json::json!([]),
        );
        assert_eq!(
            parse_video(&json).unwrap().1.unwrap(),
            Media::Uri(uri.into())
        );
    }

    #[test]
    fn video_failures_carry_the_reason() {
        let json = interaction(
            "completed",
            serde_json::json!([{"type": "model_output", "content": [{"type": "text", "text": "blocked"}]}]),
            serde_json::json!([]),
        );
        let m = parse_video(&json).unwrap().1.unwrap_err();
        assert!(m.contains("no video") && m.contains("blocked"), "{m}");
        let json = interaction(
            "failed",
            serde_json::json!([]),
            serde_json::json!([{"message": "boom"}]),
        );
        assert!(parse_video(&json).unwrap().1.unwrap_err().contains("boom"));
    }

    #[test]
    fn file_ids_only_come_from_google_addresses() {
        let ok = "https://generativelanguage.googleapis.com/v1beta/files/abc-1:download?alt=media";
        assert_eq!(file_id(ok).as_deref(), Some("abc-1"));
        assert_eq!(
            file_id("https://generativelanguage.googleapis.com/v1beta/files/xyz").as_deref(),
            Some("xyz")
        );
        assert!(file_id("https://evil.example/v1beta/files/abc:download").is_none());
        assert!(file_id("http://generativelanguage.googleapis.com/v1beta/files/abc").is_none());
        assert!(file_id("https://generativelanguage.googleapis.com/v1beta/other").is_none());
    }

    #[test]
    fn file_state_parsing() {
        assert_eq!(
            parse_file_state(r#"{"state":"ACTIVE"}"#).unwrap(),
            FileState::Ready
        );
        assert_eq!(
            parse_file_state(r#"{"state":"PROCESSING"}"#).unwrap(),
            FileState::Processing
        );
        assert_eq!(
            parse_file_state(r#"{"state":"FAILED"}"#).unwrap(),
            FileState::Failed
        );
        assert_eq!(parse_file_state("{}").unwrap(), FileState::Ready);
        assert!(parse_file_state("nope").is_err());
    }

    #[test]
    fn video_prices() {
        assert_eq!(video_price_per_second("720p"), Some(0.07));
        assert_eq!(video_price_per_second("4k"), Some(0.209));
        assert_eq!(video_price_per_second("2k"), None);
    }
}
