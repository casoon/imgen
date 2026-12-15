//! The local backend: an [`ImageBackend`] with `Locality::Local` that serves jobs through one
//! persistent worker process.
//!
//! - One worker at a time and one job at a time (parallelism 1, enforced by a lock).
//! - Weights are loaded once per worker: `load_model` is sent when a worker starts, never again.
//!   A different model replaces the worker (ordered shutdown, process reaped) because only the
//!   end of the process reliably frees the model memory.
//! - A crashed or timed-out worker fails the running job with an error and is replaced on the
//!   next job.
//! - Output files are registered in the project's [`ArtifactRegistry`] before the worker writes
//!   them; the owner persists them with [`LocalBackend::take_artifacts`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::protocol::HandshakeInfo;
use super::resources::{admit, AdjustPolicy, Admission, EstimateParams, MemoryBudget};
use super::worker::{WorkerError, WorkerProcess, WorkerSpec};
use crate::backend::{
    BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle, JobStatus, Locality,
};
use crate::fsguard::{ensure_dir, read_limited, validate_relative, ArtifactRegistry};
use crate::models::catalog::{Catalog, JobRequirements, Platform};
use crate::models::store::ModelStore;

/// Upper bound for an image the worker may hand back.
const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone)]
pub struct LocalConfig {
    pub worker: WorkerSpec,
    pub budget: MemoryBudget,
    pub estimate: EstimateParams,
    /// `Reject` unless the user explicitly agreed to smaller output.
    pub adjust: AdjustPolicy,
    /// Project-relative directory for worker output.
    pub output_dir: String,
    /// Per model id: engine parameters passed to `load_model` unchanged.
    pub engine_params: HashMap<String, serde_json::Value>,
    /// Platform of this host; a catalog entry restricted to other platforms is refused before
    /// a worker starts. `None`: imgen has no name for the host (restricted entries are refused).
    pub platform: Option<Platform>,
    /// Engine the worker starts (`mflux`, `diffusers`, `fake`); `new` reads it from the
    /// worker's `--engine` argument, `mflux` when there is none.
    pub engine: String,
}

impl LocalConfig {
    pub fn new(worker: WorkerSpec, budget: MemoryBudget) -> Self {
        let engine = worker
            .args
            .iter()
            .position(|a| a == "--engine")
            .and_then(|i| worker.args.get(i + 1))
            .cloned()
            .unwrap_or_else(|| "mflux".into());
        Self {
            platform: Platform::host(),
            engine,
            worker,
            budget,
            estimate: EstimateParams::default(),
            adjust: AdjustPolicy::Reject,
            output_dir: ".imgen/worker".into(),
            engine_params: HashMap::new(),
        }
    }
}

/// Counters for diagnostics and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Worker processes started.
    pub spawns: u64,
    /// `load_model` requests sent.
    pub load_requests: u64,
    /// Workers replaced because the model changed.
    pub model_switches: u64,
    /// Workers lost to a crash, timeout or protocol violation.
    pub failures: u64,
}

struct Slot {
    worker: WorkerProcess,
    model: String,
}

#[derive(Default)]
struct State {
    slot: Option<Slot>,
    stats: Stats,
    last_admission: Option<Admission>,
    counter: u64,
}

struct Inner {
    catalog: Catalog,
    store: Option<ModelStore>,
    cfg: LocalConfig,
    state: Mutex<State>,
    registry: Mutex<ArtifactRegistry>,
    version: String,
}

#[derive(Clone)]
pub struct LocalBackend {
    inner: Arc<Inner>,
}

impl LocalBackend {
    /// `store`: when given, a model must be installed there (verified offline use); without it
    /// the worker is told no model path.
    pub fn new(catalog: Catalog, store: Option<ModelStore>, cfg: LocalConfig) -> Self {
        let registry = ArtifactRegistry::new(&cfg.worker.work_dir);
        Self {
            inner: Arc::new(Inner {
                catalog,
                store,
                cfg,
                state: Mutex::new(State::default()),
                registry: Mutex::new(registry),
                version: format!("local-worker/{}", super::protocol::PROTOCOL_VERSION),
            }),
        }
    }

    pub fn stats(&self) -> Stats {
        self.inner.state.lock().unwrap().stats
    }

    /// The size the last job was admitted at (after an agreed adjustment, if any).
    pub fn last_admission(&self) -> Option<Admission> {
        self.inner.state.lock().unwrap().last_admission.clone()
    }

    /// Pid of the running worker, if one is up.
    pub fn worker_pid(&self) -> Option<u32> {
        let mut st = self.inner.state.lock().unwrap();
        let s = st.slot.as_mut()?;
        s.worker.is_alive().then(|| s.worker.pid())
    }

    /// Handshake data of the running worker (versions of worker and engine).
    pub fn worker_info(&self) -> Option<HandshakeInfo> {
        let st = self.inner.state.lock().unwrap();
        st.slot.as_ref().map(|s| s.worker.info().clone())
    }

    /// Ask the running worker for its state.
    pub fn health(&self) -> Option<Result<super::protocol::HealthInfo, WorkerError>> {
        let mut st = self.inner.state.lock().unwrap();
        st.slot.as_mut().map(|s| s.worker.health())
    }

    /// Project-relative paths the worker wrote or may have left behind, to be merged into the
    /// build state's artifact set.
    pub fn registered_artifacts(&self) -> Vec<String> {
        let reg = self.inner.registry.lock().unwrap();
        reg.entries().cloned().collect()
    }

    /// Delete all registered worker artifacts (and nothing else).
    pub fn clean_artifacts(&self) -> Result<usize, crate::fsguard::CleanupError> {
        self.inner.registry.lock().unwrap().remove_all()
    }

    /// Ordered shutdown of the running worker.
    pub fn shutdown(&self) {
        let slot = self.inner.state.lock().unwrap().slot.take();
        if let Some(s) = slot {
            s.worker.shutdown();
        }
    }
}

impl Inner {
    fn run(&self, req: &GenerationRequest) -> Result<(String, String), BackendError> {
        let entry = self
            .catalog
            .check_job(&JobRequirements {
                model: req.model.clone(),
                width: req.width,
                height: req.height,
                references: req.references.len(),
                features: Vec::new(),
            })
            .map_err(|e| BackendError::ModelUnavailable(e.to_string()))?;

        let mut why: Vec<String> = Vec::new();
        why.extend(entry.platform_mismatch(self.cfg.platform));
        why.extend(entry.engine_mismatch(&self.cfg.engine));
        if !why.is_empty() {
            return Err(BackendError::ModelUnavailable(format!(
                "{} cannot run here: {}",
                entry.id,
                why.join("; ")
            )));
        }

        let model_dir = match &self.store {
            Some(store) => Some(
                store
                    .installed_dir(entry)
                    .ok_or_else(|| {
                        BackendError::ModelUnavailable(format!(
                            "{} is not installed; run `imgen models pull {}`",
                            entry.id, entry.id
                        ))
                    })?
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => None,
        };

        let adm = admit(
            entry,
            req.width,
            req.height,
            req.references.len(),
            &self.cfg.budget,
            &self.cfg.estimate,
            self.cfg.adjust,
        )
        .map_err(|e| BackendError::ResourceLimit(e.to_string()))?;

        let mut st = self.state.lock().unwrap();
        st.counter += 1;
        let job_id = format!("local-{}-{}", std::process::id(), st.counter);
        st.last_admission = Some(adm.clone());

        // Keep the worker only for the same model and while it is healthy; otherwise end it in
        // order and release its memory before another one starts.
        if let Some(mut slot) = st.slot.take() {
            if slot.model == req.model && slot.worker.is_alive() {
                st.slot = Some(slot);
            } else {
                if slot.model != req.model {
                    st.stats.model_switches += 1;
                }
                slot.worker.shutdown();
            }
        }
        if st.slot.is_none() {
            let worker = WorkerProcess::start(&self.cfg.worker).map_err(|e| {
                st.stats.failures += 1;
                map_error(&job_id, e)
            })?;
            st.stats.spawns += 1;
            let mut slot = Slot {
                worker,
                model: req.model.clone(),
            };
            st.stats.load_requests += 1;
            let params = self.cfg.engine_params.get(&req.model);
            if let Err(e) =
                slot.worker
                    .load_model(&entry.id, &entry.revision, model_dir.as_deref(), params)
            {
                if !matches!(e, WorkerError::Remote(_)) {
                    st.stats.failures += 1;
                }
                return Err(map_error(&job_id, e)); // `slot` drops: killed and reaped
            }
            st.slot = Some(slot);
        }

        ensure_dir(&self.cfg.worker.work_dir, &self.cfg.output_dir).map_err(|e| {
            BackendError::Transport(format!("cannot prepare output directory: {e}"))
        })?;
        let output = format!("{}/{job_id}.png", self.cfg.output_dir);
        {
            // Registered before the worker writes, so a crash cannot leave unregistered files.
            let mut reg = self.registry.lock().unwrap();
            let tmp = format!("{}.part.png", output.trim_end_matches(".png"));
            for rel in [output.clone(), tmp] {
                reg.register(&rel)
                    .map_err(|e| BackendError::Transport(e.to_string()))?;
            }
        }

        // The worker runs in the project directory, so a path relative to this process (the
        // project given as a relative path) would point elsewhere there.
        let refs = req
            .references
            .iter()
            .map(|p| std::path::absolute(p).map(|a| a.to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<String>>>()
            .map_err(|e| BackendError::Transport(e.to_string()))?;
        let slot = st.slot.as_mut().expect("worker is up");
        let res = slot.worker.generate(
            &job_id,
            &req.prompt,
            adm.width,
            adm.height,
            req.seed,
            req.steps,
            &refs,
            &output,
        );
        match res {
            Ok(info)
                if info.output == output
                    && (info.width, info.height) == (adm.width, adm.height) =>
            {
                Ok((job_id, output))
            }
            Ok(_) => {
                st.stats.failures += 1;
                st.slot = None; // dropped: killed and reaped
                Err(BackendError::InvalidResponse(
                    "worker result does not match the request".into(),
                ))
            }
            Err(e) => {
                if !matches!(e, WorkerError::Remote(_)) {
                    st.stats.failures += 1;
                    st.slot = None;
                }
                Err(map_error(&job_id, e))
            }
        }
    }
}

fn map_error(job_id: &str, e: WorkerError) -> BackendError {
    match e {
        WorkerError::Spawn(m) => BackendError::Transport(format!("cannot start worker: {m}")),
        WorkerError::Timeout { seconds, .. } => BackendError::Timeout {
            job_id: job_id.to_string(),
            seconds,
        },
        WorkerError::Protocol(m) => {
            BackendError::InvalidResponse(format!("worker protocol error: {m}"))
        }
        WorkerError::Remote(e) if e.code == "out_of_memory" => {
            BackendError::ResourceLimit(format!("worker ran out of memory: {}", e.message))
        }
        e @ (WorkerError::Crashed { .. } | WorkerError::Remote(_)) => BackendError::JobFailed {
            job_id: job_id.to_string(),
            state: "failed",
            detail: e.to_string(),
        },
    }
}

impl ImageBackend for LocalBackend {
    fn name(&self) -> &'static str {
        "local-worker"
    }

    fn version(&self) -> &str {
        &self.inner.version
    }

    fn locality(&self) -> Locality {
        Locality::Local
    }

    fn may_adjust_size(&self) -> bool {
        self.inner.cfg.adjust == AdjustPolicy::AllowDownscale
    }

    fn finish(&self) -> Vec<String> {
        self.shutdown();
        self.registered_artifacts()
    }

    async fn capabilities(&self, model: &str) -> Result<Capabilities, BackendError> {
        self.inner
            .catalog
            .get(model)
            .map(|e| e.to_capabilities())
            .map_err(|e| BackendError::ModelUnavailable(e.to_string()))
    }

    /// Runs the job to completion (the worker call blocks, so it runs off the async runtime);
    /// the handle is already `Succeeded` with the project-relative output path.
    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        let inner = Arc::clone(&self.inner);
        let req = req.clone();
        let (id, output) = tokio::task::spawn_blocking(move || inner.run(&req))
            .await
            .map_err(|e| BackendError::Transport(format!("worker task failed: {e}")))??;
        Ok(JobHandle {
            id,
            status: JobStatus::Succeeded { output_url: output },
            poll_hint: None,
        })
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        Ok(handle.status.clone())
    }

    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError> {
        validate_relative(output_url)
            .map_err(|e| BackendError::InvalidResponse(format!("worker output path: {e}")))?;
        let path = crate::fsguard::resolve_file(
            &self.inner.cfg.worker.work_dir,
            output_url,
            MAX_OUTPUT_BYTES,
        )
        .map_err(|e| BackendError::InvalidResponse(format!("worker output: {e}")))?;
        read_limited(&path, MAX_OUTPUT_BYTES)
            .map_err(|e| BackendError::InvalidResponse(format!("worker output: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    use super::*;
    use crate::backend::{run_job, OutputFormat, PollOptions};
    use crate::local::resources::BudgetProfile;
    use crate::local::worker::Timeouts;
    use crate::models::testutil::TempDir;

    fn have_python() -> bool {
        Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    macro_rules! need_python {
        () => {
            if !have_python() {
                eprintln!("SKIPPED: python3 not available (fake worker needs it)");
                return;
            }
        };
    }

    const CATALOG: &str = r#"{"schema_version":1,"catalog_revision":"t","models":[
      {"id":"fixture/a","revision":"r1","backend":"mock",
       "capabilities":{"max_references":2},"limits":{"min_side":256,"max_side":4096},
       "license":{"spdx":"LicenseRef-fixture"},"source":{"url":"https://example.invalid/a"},
       "files":[{"path":"w","sha256":"0000000000000000000000000000000000000000000000000000000000000000","size":6442450944}],
       "fixture":true},
      {"id":"fixture/b","revision":"r1","backend":"mock",
       "capabilities":{"max_references":0},"limits":{"min_side":256,"max_side":4096},
       "license":{"spdx":"LicenseRef-fixture"},"source":{"url":"https://example.invalid/b"},
       "files":[],"fixture":true}]}"#;

    /// Two `local-worker` entries: one MFLUX-only on macOS, one diffusers on Windows/Linux.
    const WORKER_CATALOG: &str = r#"{"schema_version":1,"catalog_revision":"t","models":[
      {"id":"fixture/mac","revision":"r1","backend":"local-worker","engine":"mflux",
       "platforms":["macos-arm64"],
       "capabilities":{"max_references":0},"limits":{"min_side":256,"max_side":4096},
       "license":{"spdx":"LicenseRef-fixture"},"source":{"url":"https://example.invalid/a"},
       "files":[],"fixture":true},
      {"id":"fixture/nv","revision":"r1","backend":"local-worker","engine":"diffusers",
       "platforms":["windows-x86_64","linux-x86_64"],
       "capabilities":{"max_references":0},"limits":{"min_side":256,"max_side":4096},
       "license":{"spdx":"LicenseRef-fixture"},"source":{"url":"https://example.invalid/b"},
       "files":[],"fixture":true}]}"#;

    fn spec(dir: &TempDir, extra: &[&str]) -> WorkerSpec {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("worker/imgen_worker.py");
        let mut args = vec![
            script.to_string_lossy().into_owned(),
            "--engine".into(),
            "fake".into(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        WorkerSpec {
            program: "python3".into(),
            args,
            work_dir: dir.path().to_path_buf(),
            timeouts: Timeouts {
                handshake: Duration::from_secs(20),
                health: Duration::from_secs(10),
                load: Duration::from_secs(20),
                generate: Duration::from_secs(20),
                shutdown: Duration::from_secs(5),
            },
        }
    }

    fn backend(dir: &TempDir, extra: &[&str]) -> LocalBackend {
        let cfg = LocalConfig::new(
            spec(dir, extra),
            MemoryBudget::profile(BudgetProfile::Unified16),
        );
        LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg)
    }

    fn req(model: &str, prompt: &str) -> GenerationRequest {
        GenerationRequest {
            prompt: prompt.into(),
            model: model.into(),
            width: 1024,
            height: 576,
            output_format: OutputFormat::Png,
            references: vec![],
            seed: Some(7),
            steps: None,
        }
    }

    fn poll() -> PollOptions {
        PollOptions {
            interval: Duration::from_millis(1),
            timeout: Duration::from_secs(30),
        }
    }

    async fn run(b: &LocalBackend, r: &GenerationRequest) -> Result<Vec<u8>, BackendError> {
        let caps = b.capabilities(&r.model).await?;
        run_job(b, r, &caps, poll()).await.map(|g| g.bytes)
    }

    fn alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn is_local_and_not_cloud() {
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        assert_eq!(b.locality(), Locality::Local);
    }

    #[tokio::test]
    async fn two_jobs_with_the_same_model_load_weights_once() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        let one = run(&b, &req("fixture/a", "first")).await.unwrap();
        let two = run(&b, &req("fixture/a", "second")).await.unwrap();
        assert!(one.starts_with(b"\x89PNG") && two.starts_with(b"\x89PNG"));

        // Evidence from the worker itself, not only from the host's counters.
        let health = b.health().unwrap().unwrap();
        assert_eq!(health.model.as_deref(), Some("fixture/a"));
        assert_eq!(health.load_count, 1);
        assert_eq!(health.jobs_done, 2);
        let s = b.stats();
        assert_eq!((s.spawns, s.load_requests, s.model_switches), (1, 1, 0));
        assert_eq!(b.worker_info().unwrap().engine, "fake");
        b.shutdown();
    }

    #[tokio::test]
    async fn relative_reference_is_found_by_the_worker_in_another_directory() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        // Relative to this process, not to the worker's directory.
        let mut r = req("fixture/a", "with a reference");
        r.references = vec![PathBuf::from("examples/local-gallery/fox.webp")];
        assert!(r.references[0].is_file());
        let png = run(&b, &r).await.unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        b.shutdown();
    }

    #[tokio::test]
    async fn model_switch_ends_the_old_worker_before_the_new_one_loads() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        run(&b, &req("fixture/a", "x")).await.unwrap();
        let first = b.worker_pid().unwrap();
        assert!(alive(first));

        run(&b, &req("fixture/b", "y")).await.unwrap();
        let second = b.worker_pid().unwrap();
        assert_ne!(first, second);
        assert!(!alive(first), "old worker must be gone (no zombie)");
        assert!(alive(second));
        assert_eq!(b.health().unwrap().unwrap().load_count, 1);
        let s = b.stats();
        assert_eq!((s.spawns, s.load_requests, s.model_switches), (2, 2, 1));

        b.shutdown();
        assert!(!alive(second), "shutdown leaves no worker behind");
        assert_eq!(b.worker_pid(), None);
    }

    #[tokio::test]
    async fn crash_fails_the_job_and_the_next_job_restarts_the_worker() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        run(&b, &req("fixture/a", "ok")).await.unwrap();
        let before = b.worker_pid().unwrap();

        let err = run(&b, &req("fixture/a", "__crash__")).await.unwrap_err();
        let BackendError::JobFailed { detail, .. } = &err else {
            panic!("{err:?}")
        };
        assert!(detail.contains("crashed"), "{detail}");
        assert!(
            detail.contains("simulated crash"),
            "stderr tail is reported: {detail}"
        );
        assert_eq!(b.worker_pid(), None, "dead worker is not kept");
        assert!(!alive(before));

        run(&b, &req("fixture/a", "again")).await.unwrap();
        let s = b.stats();
        assert_eq!((s.spawns, s.failures, s.load_requests), (2, 1, 2));
        assert_ne!(b.worker_pid().unwrap(), before);
        b.shutdown();
    }

    #[tokio::test]
    async fn hanging_worker_times_out_and_is_stopped() {
        need_python!();
        let dir = TempDir::new();
        let mut cfg = LocalConfig::new(
            spec(&dir, &[]),
            MemoryBudget::profile(BudgetProfile::Unified16),
        );
        cfg.worker.timeouts.generate = Duration::from_millis(800);
        let b = LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg);

        let err = run(&b, &req("fixture/a", "__hang__")).await.unwrap_err();
        assert!(matches!(err, BackendError::Timeout { .. }), "{err:?}");
        assert_eq!(b.worker_pid(), None);
        run(&b, &req("fixture/a", "fine")).await.unwrap();
        assert_eq!(b.stats().spawns, 2);
        b.shutdown();
    }

    #[tokio::test]
    async fn remote_error_keeps_the_worker() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        let err = run(&b, &req("fixture/a", "__error__")).await.unwrap_err();
        assert!(matches!(err, BackendError::JobFailed { .. }), "{err:?}");
        let pid = b.worker_pid().expect("worker survives an error answer");
        run(&b, &req("fixture/a", "next")).await.unwrap();
        assert_eq!(b.worker_pid(), Some(pid));
        assert_eq!(b.stats().failures, 0);
        b.shutdown();
    }

    #[tokio::test]
    async fn incompatible_protocol_is_refused_at_handshake() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &["--fake-protocol", "99"]);
        let err = run(&b, &req("fixture/a", "x")).await.unwrap_err();
        assert!(
            matches!(&err, BackendError::InvalidResponse(m) if m.contains("protocol 99")),
            "{err:?}"
        );
        assert_eq!(b.worker_pid(), None);
    }

    #[test]
    fn real_engine_reports_availability_and_refuses_to_load_when_not_installed() {
        need_python!();
        let dir = TempDir::new();
        let mut sp = spec(&dir, &[]);
        sp.args[2] = "mflux".into(); // the real engine instead of the fake one
        let mut w = WorkerProcess::start(&sp).unwrap();
        let info = w.info().clone();
        assert_eq!(info.engine, "mflux");
        if info.engine_available {
            eprintln!(
                "SKIPPED rest: mflux is installed here (version {:?})",
                info.engine_version
            );
            return;
        }
        assert_eq!(info.engine_version, None);
        let err = w.load_model("fixture/a", "r1", None, None).unwrap_err();
        assert!(
            matches!(&err, WorkerError::Remote(e) if e.code == "engine_missing"),
            "{err:?}"
        );
        assert!(w.is_alive(), "an error answer does not stop the worker");
        w.shutdown();
    }

    #[tokio::test]
    async fn missing_worker_program_is_an_error_not_a_panic() {
        let dir = TempDir::new();
        let mut cfg = LocalConfig::new(
            spec(&dir, &[]),
            MemoryBudget::profile(BudgetProfile::Unified16),
        );
        cfg.worker.program = "/nonexistent/imgen-worker".into();
        let b = LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg);
        let err = run(&b, &req("fixture/a", "x")).await.unwrap_err();
        assert!(matches!(err, BackendError::Transport(_)), "{err:?}");
    }

    #[tokio::test]
    async fn shell_is_refused_as_worker_program() {
        let dir = TempDir::new();
        let mut cfg = LocalConfig::new(
            spec(&dir, &[]),
            MemoryBudget::profile(BudgetProfile::Unified16),
        );
        cfg.worker.program = "sh".into();
        let b = LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg);
        let err = run(&b, &req("fixture/a", "x")).await.unwrap_err();
        assert!(err.to_string().contains("never through a shell"), "{err}");
    }

    #[tokio::test]
    async fn unknown_model_is_rejected_before_any_worker_starts() {
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        let err = b.capabilities("nope/x").await.unwrap_err();
        assert!(matches!(err, BackendError::ModelUnavailable(_)));
        let err = b.submit(&req("nope/x", "x")).await.unwrap_err();
        assert!(matches!(err, BackendError::ModelUnavailable(_)));
        assert_eq!(b.stats().spawns, 0);
    }

    #[tokio::test]
    async fn too_large_job_is_rejected_with_reason_before_any_worker_starts() {
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        let mut r = req("fixture/a", "x");
        r.width = 4096;
        r.height = 4096;
        let err = b.submit(&r).await.unwrap_err();
        let BackendError::ResourceLimit(m) = &err else {
            panic!("{err:?}")
        };
        assert!(m.contains("4096x4096") && m.contains("budget"), "{m}");
        assert_eq!(b.stats().spawns, 0);
    }

    #[tokio::test]
    async fn too_large_job_runs_smaller_only_with_explicit_consent() {
        need_python!();
        let dir = TempDir::new();
        let mut cfg = LocalConfig::new(
            spec(&dir, &[]),
            MemoryBudget::profile(BudgetProfile::Unified16),
        );
        cfg.adjust = AdjustPolicy::AllowDownscale;
        let b = LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg);
        let mut r = req("fixture/a", "x");
        r.width = 4096;
        r.height = 2304;
        run(&b, &r).await.unwrap();
        let adm = b.last_admission().unwrap();
        assert!(adm.adjusted && adm.width < 4096 && adm.height < 2304);
        // `Inner::run` verified that the worker received and echoed exactly this size.
        b.shutdown();
    }

    #[tokio::test]
    async fn explicit_model_is_refused_for_the_wrong_platform_or_engine_before_a_worker_starts() {
        let dir = TempDir::new();
        let mk = |platform: Option<Platform>, engine: &str| {
            let mut cfg = LocalConfig::new(
                spec(&dir, &[]),
                MemoryBudget::profile(BudgetProfile::Unified16),
            );
            cfg.platform = platform;
            cfg.engine = engine.into();
            LocalBackend::new(Catalog::parse(WORKER_CATALOG).unwrap(), None, cfg)
        };
        // Windows host, diffusers engine: the macOS-only MFLUX entry is refused on both counts.
        let b = mk(Some(Platform::WindowsX86_64), "diffusers");
        let err = b.submit(&req("fixture/mac", "x")).await.unwrap_err();
        let BackendError::ModelUnavailable(m) = &err else {
            panic!("{err:?}")
        };
        assert!(
            m.contains("not for windows-x86_64") && m.contains("needs engine mflux"),
            "{m}"
        );
        // Right platform, wrong engine; unknown host platform is refused for restricted entries.
        let b2 = mk(Some(Platform::LinuxX86_64), "mflux");
        let err = b2.submit(&req("fixture/nv", "x")).await.unwrap_err();
        assert!(
            matches!(&err, BackendError::ModelUnavailable(m) if m.contains("needs engine diffusers")),
            "{err:?}"
        );
        let b3 = mk(None, "diffusers");
        let err = b3.submit(&req("fixture/nv", "x")).await.unwrap_err();
        assert!(
            matches!(&err, BackendError::ModelUnavailable(m) if m.contains("not for this platform")),
            "{err:?}"
        );
        assert_eq!(
            (b.stats().spawns, b2.stats().spawns, b3.stats().spawns),
            (0, 0, 0)
        );
    }

    #[tokio::test]
    async fn explicit_model_on_the_matching_platform_and_engine_runs() {
        need_python!();
        let dir = TempDir::new();
        let mut cfg = LocalConfig::new(
            spec(&dir, &[]),
            MemoryBudget::profile(BudgetProfile::Unified16),
        );
        assert_eq!(
            cfg.engine, "fake",
            "taken from the worker's --engine argument"
        );
        cfg.platform = Some(Platform::LinuxX86_64);
        cfg.engine = "diffusers".into(); // what the entry needs; the worker here is the fake
        let b = LocalBackend::new(Catalog::parse(WORKER_CATALOG).unwrap(), None, cfg);
        run(&b, &req("fixture/nv", "ok")).await.unwrap();
        b.shutdown();
    }

    #[tokio::test]
    async fn out_of_memory_answer_is_a_resource_limit_and_keeps_the_worker() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        let err = run(&b, &req("fixture/a", "__oom__")).await.unwrap_err();
        let BackendError::ResourceLimit(m) = &err else {
            panic!("{err:?}")
        };
        assert!(m.contains("out of memory"), "{m}");
        let pid = b.worker_pid().expect("worker survives an OOM answer");
        run(&b, &req("fixture/a", "smaller")).await.unwrap();
        assert_eq!(b.worker_pid(), Some(pid));
        assert_eq!(b.stats().failures, 0);
        b.shutdown();
    }

    #[tokio::test]
    async fn eight_gb_vram_profile_applies_to_the_backend() {
        let dir = TempDir::new();
        let cfg = LocalConfig::new(spec(&dir, &[]), MemoryBudget::profile(BudgetProfile::Vram8));
        let b = LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg);
        let err = b.submit(&req("fixture/a", "x")).await.unwrap_err();
        assert!(matches!(err, BackendError::ResourceLimit(_)), "{err:?}");
    }

    #[tokio::test]
    async fn concurrent_jobs_are_serialized_on_one_worker() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        let (q1, q2, q3) = (
            req("fixture/a", "1"),
            req("fixture/a", "2"),
            req("fixture/a", "3"),
        );
        let (r1, r2, r3) = tokio::join!(run(&b, &q1), run(&b, &q2), run(&b, &q3));
        r1.unwrap();
        r2.unwrap();
        r3.unwrap();
        let s = b.stats();
        assert_eq!((s.spawns, s.load_requests), (1, 1));
        assert_eq!(b.health().unwrap().unwrap().jobs_done, 3);
        b.shutdown();
    }

    #[tokio::test]
    async fn worker_artifacts_use_the_project_registry_and_cleanup_spares_foreign_files() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        run(&b, &req("fixture/a", "x")).await.unwrap();
        run(&b, &req("fixture/a", "y")).await.unwrap();

        let foreign = dir.path().join(".imgen/worker/user-notes.txt");
        std::fs::write(&foreign, "keep").unwrap();

        let reg = b.registered_artifacts();
        let outputs: Vec<&String> = reg
            .iter()
            .filter(|r| r.ends_with(".png") && !r.ends_with(".part.png"))
            .collect();
        assert_eq!(outputs.len(), 2);
        for rel in &outputs {
            assert!(dir.path().join(rel).is_file());
        }
        // The persisted form (build state) rebuilds the same registry and cleans only those.
        let mut persisted =
            ArtifactRegistry::with_entries(dir.path(), reg.iter().cloned()).unwrap();
        assert_eq!(persisted.remove_all().unwrap(), 2);
        assert!(foreign.is_file(), "unregistered file must survive");
        assert!(persisted.remove(".imgen/worker/user-notes.txt").is_err());
        b.shutdown();
    }

    #[tokio::test]
    async fn crash_leaves_no_unregistered_files() {
        need_python!();
        let dir = TempDir::new();
        let b = backend(&dir, &[]);
        run(&b, &req("fixture/a", "__crash_partial__"))
            .await
            .unwrap_err();
        let reg = b.registered_artifacts();
        let on_disk: Vec<String> = std::fs::read_dir(dir.path().join(".imgen/worker"))
            .unwrap()
            .map(|e| format!(".imgen/worker/{}", e.unwrap().file_name().to_string_lossy()))
            .collect();
        assert!(!on_disk.is_empty(), "the crash left a partial file");
        for f in &on_disk {
            assert!(reg.contains(f), "{f} is not registered");
        }
        assert_eq!(b.clean_artifacts().unwrap(), on_disk.len());
    }

    /// Hardware test (LOC-001): real MFLUX through the real worker. Not run in CI or here.
    /// Run on an Apple Silicon Mac with MFLUX installed and model weights present:
    /// `IMGEN_HW_PARAMS=params.json cargo test hardware_ -- --ignored --nocapture`
    /// (`IMGEN_HW_PYTHON` selects the interpreter, default `python3`).
    #[tokio::test]
    #[ignore = "needs Apple Silicon, MFLUX and model weights (LOC-001); set IMGEN_HW_PARAMS"]
    async fn hardware_mflux_generates_a_16_9_image() {
        let params_file = std::env::var("IMGEN_HW_PARAMS").expect("IMGEN_HW_PARAMS is not set");
        let params: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(params_file).unwrap()).unwrap();
        let dir = TempDir::new();
        let mut sp = spec(&dir, &[]);
        sp.program = std::env::var("IMGEN_HW_PYTHON")
            .unwrap_or_else(|_| "python3".into())
            .into();
        sp.args[2] = "mflux".into();
        let mut cfg = LocalConfig::new(sp, MemoryBudget::detect().expect("macOS memory"));
        cfg.engine_params.insert("fixture/b".into(), params);
        let b = LocalBackend::new(Catalog::parse(CATALOG).unwrap(), None, cfg);
        let bytes = run(&b, &req("fixture/b", "a lighthouse at dusk"))
            .await
            .unwrap();
        let img = image::load_from_memory(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (1024, 576));
        println!("worker: {:?}", b.worker_info());
        println!("health: {:?}", b.health());
        b.shutdown();
    }

    /// Hardware test (Windows/Linux, NVIDIA): the diffusers engine through the real worker,
    /// driven at the worker level because the model directory comes from the environment.
    /// Not run in CI or here. Needs torch with CUDA, diffusers and a model directory:
    /// `IMGEN_HW_PARAMS=params.json IMGEN_HW_MODEL_DIR=/path/to/model \
    ///  cargo test hardware_diffusers -- --ignored --nocapture`
    /// (`IMGEN_HW_PYTHON` selects the interpreter: `python3`, `python` or `py`).
    #[test]
    #[ignore = "needs an NVIDIA GPU, torch+diffusers and model weights; set IMGEN_HW_PARAMS and IMGEN_HW_MODEL_DIR"]
    fn hardware_diffusers_generates_a_16_9_image_and_reports_vram() {
        let params_file = std::env::var("IMGEN_HW_PARAMS").expect("IMGEN_HW_PARAMS is not set");
        let model_dir = std::env::var("IMGEN_HW_MODEL_DIR").expect("IMGEN_HW_MODEL_DIR is not set");
        let params: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(params_file).unwrap()).unwrap();
        let dir = TempDir::new();
        let mut sp = spec(&dir, &[]);
        sp.program = std::env::var("IMGEN_HW_PYTHON")
            .unwrap_or_else(|_| "python3".into())
            .into();
        sp.args[2] = "diffusers".into();
        sp.timeouts.load = Duration::from_secs(900);
        sp.timeouts.generate = Duration::from_secs(900);
        let mut w = WorkerProcess::start(&sp).unwrap();
        let info = w.info().clone();
        println!("worker: {info:?}");
        assert!(
            info.engine_available,
            "torch with CUDA and diffusers are needed"
        );
        let load = w
            .load_model("hw/model", "r", Some(&model_dir), Some(&params))
            .unwrap();
        println!("load: {load:?}");
        let out = ".imgen/worker/hw.png";
        ensure_dir(dir.path(), ".imgen/worker").unwrap();
        let g = w
            .generate(
                "hw-1",
                "a lighthouse at dusk",
                1024,
                576,
                Some(1),
                None,
                &[],
                out,
            )
            .unwrap();
        println!("generate: {g:?}");
        assert_eq!((g.width, g.height), (1024, 576));
        assert!(
            g.peak_vram_bytes.is_some_and(|b| b > 0),
            "VRAM peak is reported"
        );
        let img = image::load_from_memory(&std::fs::read(dir.path().join(out)).unwrap()).unwrap();
        assert_eq!((img.width(), img.height()), (1024, 576));
        println!("health: {:?}", w.health());
        w.shutdown();
    }
}
