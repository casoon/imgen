//! Backend contract: typed requests, results, capabilities, errors and job status,
//! plus the asynchronous [`ImageBackend`] trait that provider adapters implement.

use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::security::{ensure_egress, CloudConsent, EgressDenied};

pub mod fal;
pub mod gemini;
pub mod higgsfield;
#[cfg(test)]
pub mod mock;
pub mod replicate;
pub mod segmind;

/// A cloud provider the prompt and batch modes can send jobs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Replicate,
    Gemini,
    Higgsfield,
    Fal,
    Segmind,
}

impl Provider {
    /// The model a job of this provider uses when neither the job nor `--model` names one.
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Replicate => crate::project::DEFAULT_MODEL,
            Provider::Gemini => gemini::DEFAULT_MODEL,
            Provider::Higgsfield => higgsfield::DEFAULT_MODEL,
            Provider::Fal => fal::DEFAULT_MODEL,
            Provider::Segmind => segmind::DEFAULT_MODEL,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Replicate => "replicate",
            Provider::Gemini => "gemini",
            Provider::Higgsfield => "higgsfield",
            Provider::Fal => "fal",
            Provider::Segmind => "segmind",
        }
    }
}

// ---------------------------------------------------------------------------
// Requests and results
// ---------------------------------------------------------------------------

/// Requested image encoding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutputFormat {
    Png,
    Webp { quality: f32 },
}

/// A provider-independent image generation request.
#[derive(Debug, Clone, PartialEq)]
pub struct GenerationRequest {
    pub prompt: String,
    pub model: String,
    pub width: u32,
    pub height: u32,
    pub output_format: OutputFormat,
    /// Reference images. Rejected before inference when the backend does not support them.
    pub references: Vec<PathBuf>,
    /// Sampling seed. Adapters pass it on only when the model knows the parameter.
    pub seed: Option<u64>,
    /// Number of inference steps. Adapters pass it on only when the model knows the parameter.
    pub steps: Option<u32>,
}

/// The finished image of a job.
#[derive(Debug)]
pub struct GenerationResult {
    pub bytes: Vec<u8>,
}

/// Where inference runs. Anything that talks to an external service is `Cloud`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locality {
    Local,
    Cloud,
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

/// What a backend can do for one model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capabilities {
    /// Model revision the backend resolved, if it has the concept.
    pub model_revision: Option<String>,
    /// Allowed aspect ratios ("W:H" or "custom"); `None` when the model takes free width/height.
    pub aspect_ratios: Option<Vec<String>>,
    /// The provider can deliver the requested output format directly.
    pub native_output_format: bool,
    /// Maximum number of reference images; `0` means none are supported.
    pub max_references: usize,
}

/// A feature a request may need that not every backend offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    ReferenceImages,
}

impl fmt::Display for Feature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Feature::ReferenceImages => f.write_str("reference images"),
        }
    }
}

/// Reject requests the backend cannot serve. Runs before any inference is started.
pub fn validate_request(
    backend: &str,
    req: &GenerationRequest,
    caps: &Capabilities,
) -> Result<(), BackendError> {
    if req.references.len() > caps.max_references {
        return Err(BackendError::UnsupportedFeature {
            backend: backend.to_string(),
            model: req.model.clone(),
            feature: Feature::ReferenceImages,
            detail: format!(
                "{} given, at most {} supported",
                req.references.len(),
                caps.max_references
            ),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum BackendError {
    /// The request needs a feature the backend/model does not offer; no inference was started.
    UnsupportedFeature {
        backend: String,
        model: String,
        feature: Feature,
        detail: String,
    },
    /// The model could not be resolved or is unusable.
    ModelUnavailable(String),
    /// The job does not fit the local resource budget; nothing was started.
    ResourceLimit(String),
    /// The provider API answered with an error status.
    Api {
        provider: &'static str,
        status: u16,
        message: String,
    },
    /// Still rate limited after all retries.
    RateLimited { retries: u32, body: String },
    /// The job did not finish in time.
    Timeout { job_id: String, seconds: u64 },
    /// The provider reported the job as failed or cancelled.
    JobFailed {
        job_id: String,
        state: &'static str,
        detail: String,
    },
    /// Network or transport problem.
    Transport(String),
    /// The provider answer could not be understood.
    InvalidResponse(String),
    /// The backend would send data to an external service without approval.
    EgressDenied(EgressDenied),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::UnsupportedFeature {
                backend,
                model,
                feature,
                detail,
            } => write!(
                f,
                "Backend {backend} with model {model} does not support {feature}: {detail}"
            ),
            BackendError::ModelUnavailable(m) | BackendError::ResourceLimit(m) => f.write_str(m),
            BackendError::Api {
                provider,
                status,
                message,
            } => write!(f, "{provider} API returned {status}: {message}"),
            BackendError::RateLimited { retries: 0, body } => write!(f, "Rate limited: {body}"),
            BackendError::RateLimited { retries, body } => {
                write!(f, "Rate limited after {retries} retries: {body}")
            }
            BackendError::Timeout { job_id, seconds } => write!(
                f,
                "Timeout: prediction {job_id} did not finish within {seconds} seconds"
            ),
            BackendError::JobFailed {
                job_id,
                state,
                detail,
            } => write!(f, "Prediction {job_id} {state}: {detail}"),
            BackendError::Transport(m) | BackendError::InvalidResponse(m) => f.write_str(m),
            BackendError::EgressDenied(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for BackendError {}

// ---------------------------------------------------------------------------
// Job status and trait
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded { output_url: String },
    Failed { message: String },
    Cancelled { message: String },
}

impl JobStatus {
    pub fn is_terminal(&self) -> bool {
        !matches!(self, JobStatus::Queued | JobStatus::Running)
    }
}

/// Handle to a submitted job. `poll_hint` is opaque adapter data (e.g. a status URL).
#[derive(Debug, Clone)]
pub struct JobHandle {
    pub id: String,
    pub status: JobStatus,
    pub poll_hint: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct PollOptions {
    pub interval: Duration,
    pub timeout: Duration,
}

/// A provider adapter. Implementations must not log or persist credentials.
#[allow(async_fn_in_trait)]
pub trait ImageBackend {
    fn name(&self) -> &'static str;

    /// Adapter version. It is part of the build fingerprint: bump it when the adapter changes
    /// what it produces for the same request.
    fn version(&self) -> &str {
        "1"
    }

    /// Whether the backend runs locally or sends data to an external service. Unless a backend
    /// says it is local, it is treated as cloud.
    fn locality(&self) -> Locality {
        Locality::Cloud
    }

    /// Whether the user agreed that the backend may produce a smaller image than requested
    /// (local memory limits). Only then is a different pixel size not an error.
    fn may_adjust_size(&self) -> bool {
        false
    }

    /// Called once when a run is over: stop what the backend started (a local worker) and return
    /// the project-relative files it created, so the build state can register them.
    fn finish(&self) -> Vec<String> {
        Vec::new()
    }

    /// Resolve what the backend can do for `model`.
    async fn capabilities(&self, model: &str) -> Result<Capabilities, BackendError>;

    /// Start a job. The request has already been validated against the capabilities.
    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError>;

    /// Query the current status of a submitted job.
    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError>;

    /// Fetch the bytes of a finished job's output.
    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError>;
}

/// Like [`run_job`], but refuses before any request when the backend is cloud-based and
/// the user has neither chosen a cloud provider nor approved cloud use for the project.
pub async fn run_job_with_consent<B: ImageBackend>(
    backend: &B,
    req: &GenerationRequest,
    caps: &Capabilities,
    poll: PollOptions,
    consent: CloudConsent,
) -> Result<GenerationResult, BackendError> {
    ensure_egress(backend.name(), backend.locality(), consent)
        .map_err(BackendError::EgressDenied)?;
    run_job(backend, req, caps, poll).await
}

/// Validate, submit, poll until done and fetch the image.
pub async fn run_job<B: ImageBackend>(
    backend: &B,
    req: &GenerationRequest,
    caps: &Capabilities,
    poll: PollOptions,
) -> Result<GenerationResult, BackendError> {
    validate_request(backend.name(), req, caps)?;

    let handle = backend.submit(req).await?;
    let mut status = handle.status.clone();

    if !status.is_terminal() {
        eprintln!("Polling for result…");
        let start = Instant::now();
        loop {
            if start.elapsed() > poll.timeout {
                return Err(BackendError::Timeout {
                    job_id: handle.id.clone(),
                    seconds: poll.timeout.as_secs(),
                });
            }
            tokio::time::sleep(poll.interval).await;
            status = backend.status(&handle).await?;
            if status.is_terminal() {
                break;
            }
        }
    }

    match status {
        JobStatus::Succeeded { output_url } => {
            eprintln!("Downloading image…");
            let bytes = backend.fetch_output(&output_url).await?;
            Ok(GenerationResult { bytes })
        }
        JobStatus::Failed { message } => Err(BackendError::JobFailed {
            job_id: handle.id,
            state: "failed",
            detail: message,
        }),
        JobStatus::Cancelled { message } => Err(BackendError::JobFailed {
            job_id: handle.id,
            state: "canceled",
            detail: message,
        }),
        JobStatus::Queued | JobStatus::Running => {
            unreachable!("loop only exits on terminal status")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockBackend;
    use super::*;

    fn req() -> GenerationRequest {
        GenerationRequest {
            prompt: "a cat".into(),
            model: "mock/model".into(),
            width: 1024,
            height: 768,
            output_format: OutputFormat::Png,
            references: vec![],
            seed: None,
            steps: None,
        }
    }

    fn fast() -> PollOptions {
        PollOptions {
            interval: Duration::from_millis(1),
            timeout: Duration::from_secs(5),
        }
    }

    #[tokio::test]
    async fn succeeds_after_polling() {
        let b = MockBackend::new(vec![
            JobStatus::Running,
            JobStatus::Succeeded {
                output_url: "mock://img".into(),
            },
        ]);
        let caps = b.capabilities("mock/model").await.unwrap();
        let res = run_job(&b, &req(), &caps, fast()).await.unwrap();
        assert_eq!(res.bytes, b.image());
        assert_eq!(b.submitted(), vec![req()]);
    }

    #[tokio::test]
    async fn failed_and_cancelled_are_typed_errors() {
        for (status, state) in [
            (
                JobStatus::Failed {
                    message: "boom".into(),
                },
                "failed",
            ),
            (
                JobStatus::Cancelled {
                    message: "stop".into(),
                },
                "canceled",
            ),
        ] {
            let b = MockBackend::new(vec![status]);
            let caps = b.capabilities("m").await.unwrap();
            let err = run_job(&b, &req(), &caps, fast()).await.unwrap_err();
            assert!(
                matches!(err, BackendError::JobFailed { state: s, .. } if s == state),
                "{err:?}"
            );
        }
    }

    #[tokio::test]
    async fn timeout_is_typed() {
        let b = MockBackend::new(vec![JobStatus::Running; 1000]);
        let caps = b.capabilities("m").await.unwrap();
        let poll = PollOptions {
            interval: Duration::from_millis(2),
            timeout: Duration::from_millis(20),
        };
        let err = run_job(&b, &req(), &caps, poll).await.unwrap_err();
        assert!(matches!(err, BackendError::Timeout { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn unsupported_feature_is_rejected_before_inference() {
        let b = MockBackend::new(vec![]);
        let caps = b.capabilities("m").await.unwrap();
        assert_eq!(caps.max_references, 0);
        let mut r = req();
        r.references = vec![PathBuf::from("ref.png")];
        let err = run_job(&b, &r, &caps, fast()).await.unwrap_err();
        assert!(
            matches!(
                err,
                BackendError::UnsupportedFeature {
                    feature: Feature::ReferenceImages,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(b.submitted().is_empty(), "submit must not be called");
    }

    #[tokio::test]
    async fn references_within_limit_are_accepted() {
        let mut b = MockBackend::new(vec![JobStatus::Succeeded {
            output_url: "mock://img".into(),
        }]);
        b.set_max_references(2);
        let caps = b.capabilities("m").await.unwrap();
        let mut r = req();
        r.references = vec![PathBuf::from("a.png"), PathBuf::from("b.png")];
        run_job(&b, &r, &caps, fast()).await.unwrap();
        r.references.push(PathBuf::from("c.png"));
        assert!(run_job(&b, &r, &caps, fast()).await.is_err());
    }

    #[test]
    fn terminal_states() {
        assert!(!JobStatus::Queued.is_terminal());
        assert!(!JobStatus::Running.is_terminal());
        assert!(JobStatus::Failed {
            message: String::new()
        }
        .is_terminal());
    }
}
