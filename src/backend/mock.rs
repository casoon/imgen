//! Deterministic in-memory backend used to exercise the backend contract without network.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
};

pub struct MockBackend {
    caps: Capabilities,
    script: Mutex<VecDeque<JobStatus>>,
    /// Status returned once the script is used up.
    fallback: JobStatus,
    submitted: Mutex<Vec<GenerationRequest>>,
    image: Vec<u8>,
    images: Mutex<VecDeque<Vec<u8>>>,
    locality: Locality,
    version: String,
    submit_error: Mutex<Option<BackendError>>,
    status_error: Mutex<Option<BackendError>>,
}

impl MockBackend {
    /// `script` holds the statuses returned by successive `status` calls; the job starts `Queued`.
    pub fn new(script: Vec<JobStatus>) -> Self {
        Self {
            caps: Capabilities::default(),
            script: Mutex::new(script.into()),
            fallback: JobStatus::Running,
            submitted: Mutex::new(Vec::new()),
            image: b"mock-image-bytes".to_vec(),
            images: Mutex::new(VecDeque::new()),
            locality: Locality::Local,
            version: "1".into(),
            submit_error: Mutex::new(None),
            status_error: Mutex::new(None),
        }
    }

    /// Every job finishes on its first status call.
    pub fn instant() -> Self {
        let mut m = Self::new(vec![]);
        m.fallback = JobStatus::Succeeded {
            output_url: "mock://image".into(),
        };
        m
    }

    pub fn set_version(&mut self, v: &str) {
        self.version = v.into();
    }

    /// Images returned by successive fetches; the last one repeats.
    pub fn set_images(&self, images: Vec<Vec<u8>>) {
        *self.images.lock().unwrap() = images.into();
    }

    /// The next `submit` fails with this error.
    pub fn fail_next_submit(&self, e: BackendError) {
        *self.submit_error.lock().unwrap() = Some(e);
    }

    /// The next `status` call fails with this error.
    pub fn fail_next_status(&self, e: BackendError) {
        *self.status_error.lock().unwrap() = Some(e);
    }

    pub fn set_max_references(&mut self, n: usize) {
        self.caps.max_references = n;
    }

    pub fn set_locality(&mut self, locality: Locality) {
        self.locality = locality;
    }

    pub fn submitted(&self) -> Vec<GenerationRequest> {
        self.submitted.lock().unwrap().clone()
    }

    pub fn image(&self) -> Vec<u8> {
        self.image.clone()
    }
}

impl ImageBackend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn locality(&self) -> Locality {
        self.locality
    }

    async fn capabilities(&self, _model: &str) -> Result<Capabilities, BackendError> {
        Ok(self.caps.clone())
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        if let Some(e) = self.submit_error.lock().unwrap().take() {
            return Err(e);
        }
        let mut submitted = self.submitted.lock().unwrap();
        submitted.push(req.clone());
        Ok(JobHandle {
            id: format!("mock-{}", submitted.len()),
            status: JobStatus::Queued,
            poll_hint: None,
        })
    }

    async fn status(&self, _handle: &JobHandle) -> Result<JobStatus, BackendError> {
        if let Some(e) = self.status_error.lock().unwrap().take() {
            return Err(e);
        }
        Ok(self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone()))
    }

    async fn fetch_output(&self, _output_url: &str) -> Result<Vec<u8>, BackendError> {
        let mut images = self.images.lock().unwrap();
        match images.len() {
            0 => Ok(self.image.clone()),
            1 => Ok(images[0].clone()),
            _ => Ok(images.pop_front().expect("non-empty")),
        }
    }
}
