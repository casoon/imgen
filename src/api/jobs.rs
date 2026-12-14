//! Background jobs for the servers: start a build, ask for its status, cancel it.
//!
//! A [`JobManager`] owns the projects it may touch ([`Registry`]) and runs every build on its own
//! thread through an [`Executor`]. Requests name a registered project by its manifest id; they
//! never carry file paths, so a client cannot point the manager at another directory. Jobs live in
//! memory; the build state of the project itself is persisted as usual, so a restarted server
//! continues where the last run stopped.
//!
//! Policy that applies to every front end:
//! - starting a build needs an explicit backend ([`BackendKind`]); nothing is chosen for the
//!   caller and a manifest's `allow_cloud` is not enough. Only a dry run may leave it out.
//! - one running job per project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    ApplyRequest, BackendChoice, Error, ErrorKind, Executor, LocalOptions, Options, Outcome, Plan,
};
use crate::project::Project;

/// Finished jobs kept for status queries; the oldest go first.
const KEEP_FINISHED: usize = 200;
/// Progress lines kept per job.
const KEEP_EVENTS: usize = 500;

/// Where a job runs. There is no default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// This machine, through the configured worker.
    Local,
    /// Replicate: data leaves the machine and the provider charges. Choosing it is the approval.
    Cloud,
}

/// The projects a server may work on and the data files they share.
#[derive(Debug, Clone)]
pub struct Registry {
    catalog: Option<PathBuf>,
    local: LocalOptions,
    benchmarks: Option<PathBuf>,
    prices: Option<PathBuf>,
    hardware: Option<String>,
    projects: BTreeMap<String, PathBuf>,
}

impl Registry {
    /// `catalog`, `local`, `benchmarks`, `prices` and `hardware` are set by whoever starts the
    /// server and apply to all projects.
    pub fn new(
        catalog: Option<PathBuf>,
        local: LocalOptions,
        benchmarks: Option<PathBuf>,
        prices: Option<PathBuf>,
        hardware: Option<String>,
    ) -> Self {
        Self {
            catalog,
            local,
            benchmarks,
            prices,
            hardware,
            projects: BTreeMap::new(),
        }
    }

    /// Registers a project directory or manifest under its manifest id and returns the id.
    pub fn register(&mut self, path: &Path) -> Result<String, Error> {
        let project = Project::load(path).map_err(anyhow::Error::from)?;
        let id = project.manifest.project.id.value.clone();
        if self.projects.contains_key(&id) {
            return Err(Error::new(
                ErrorKind::InvalidRequest,
                format!("project id {id:?} is registered twice"),
            ));
        }
        self.projects.insert(id.clone(), project.root);
        Ok(id)
    }

    pub fn ids(&self) -> Vec<&str> {
        self.projects.keys().map(String::as_str).collect()
    }

    /// The registered project; `None` selects the only one.
    pub fn resolve(&self, id: Option<&str>) -> Result<(&str, &Path), Error> {
        let found = match id {
            Some(id) => self.projects.get_key_value(id),
            None if self.projects.len() == 1 => self.projects.iter().next(),
            None => {
                return Err(Error::new(
                    ErrorKind::InvalidRequest,
                    format!("name the project: one of {}", self.ids().join(", ")),
                ))
            }
        };
        found
            .map(|(k, v)| (k.as_str(), v.as_path()))
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "no such project"))
    }

    /// The options for a run; the backend is the caller's explicit choice.
    pub fn options(
        &self,
        id: Option<&str>,
        backend: Option<BackendKind>,
        max_cost_usd: Option<f64>,
    ) -> Result<Options, Error> {
        let (_, root) = self.resolve(id)?;
        Ok(Options {
            project: root.to_path_buf(),
            catalog: self.catalog.clone(),
            backend: match backend {
                None => BackendChoice::Manifest,
                Some(BackendKind::Local) => BackendChoice::Local(self.local.clone()),
                Some(BackendKind::Cloud) => BackendChoice::Cloud,
            },
            benchmarks: self.benchmarks.clone(),
            prices: self.prices.clone(),
            hardware: self.hardware.clone(),
            max_cost_usd,
        })
    }

    pub fn catalog(&self) -> Option<&Path> {
        self.catalog.as_deref()
    }
}

/// What to build.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSpec {
    /// Manifest id of a registered project; may be left out when there is only one.
    pub project: Option<String>,
    /// Required unless `dry_run`.
    pub backend: Option<BackendKind>,
    /// Build only this scene.
    pub scene: Option<String>,
    /// Scenes to regenerate regardless of the cache.
    #[serde(default)]
    pub force: Vec<String>,
    /// Plan only; nothing is written or sent.
    #[serde(default)]
    pub dry_run: bool,
    /// Spending limit in USD; scenes that would pass it, or whose cost is unknown, are blocked.
    pub max_cost_usd: Option<f64>,
    /// Submit external jobs again although their state is unknown (the provider may charge twice).
    #[serde(default)]
    pub retry_unclear: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    /// Everything planned was done.
    Succeeded,
    /// Finished, but work remains (blocked, pending or unresolved scenes).
    Incomplete,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_finished(self) -> bool {
        self != JobState::Running
    }
}

struct Inner {
    state: JobState,
    events: Vec<String>,
    result: Option<Value>,
    error: Option<Error>,
}

struct Job {
    id: String,
    project: String,
    backend: Option<BackendKind>,
    dry_run: bool,
    cost_estimate: Value,
    cancel: Arc<AtomicBool>,
    inner: Mutex<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// `{"known": bool, "usd": number|null, "seconds": number|null}`. `known` is false when the
/// plan could not price its jobs; nothing is guessed then.
pub fn cost_estimate(plan: &Plan) -> Value {
    json!({
        "known": plan.estimate.cost_usd.is_some(),
        "usd": plan.estimate.cost_usd,
        "seconds": plan.estimate.seconds,
    })
}

impl Job {
    /// Machine-readable hints for the caller: `{"code", "message"}` each.
    fn notices(&self) -> Vec<Value> {
        let mut n = Vec::new();
        if self.backend == Some(BackendKind::Cloud) {
            n.push(json!({
                "code": "cloud_egress",
                "message": "prompts and reference images are sent to the provider, which may charge for each job",
            }));
        }
        if self.cost_estimate["known"] == false && !self.dry_run {
            n.push(json!({
                "code": "cost_unknown",
                "message": "the cost could not be estimated; set max_cost_usd to have such scenes blocked",
            }));
        }
        n
    }

    fn snapshot(&self) -> Value {
        let i = lock(&self.inner);
        json!({
            "id": self.id,
            "project": self.project,
            "backend": self.backend,
            "dry_run": self.dry_run,
            "state": i.state,
            "cancel_requested": self.cancel.load(Ordering::SeqCst),
            "cost_estimate": self.cost_estimate,
            "notices": self.notices(),
            "events": i.events,
            "result": i.result,
            "error": i.error.as_ref().map(Error::to_json),
        })
    }
}

/// Starts builds on threads and keeps their status.
pub struct JobManager {
    exec: Arc<dyn Executor>,
    registry: Registry,
    jobs: Mutex<BTreeMap<String, Arc<Job>>>,
    next: AtomicU64,
}

impl JobManager {
    pub fn new(exec: Arc<dyn Executor>, registry: Registry) -> Self {
        Self {
            exec,
            registry,
            jobs: Mutex::new(BTreeMap::new()),
            next: AtomicU64::new(1),
        }
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The plan for a project, without starting anything. Blocks briefly (reads the project).
    pub fn plan(&self, spec: &JobSpec) -> Result<Plan, Error> {
        let opts =
            self.registry
                .options(spec.project.as_deref(), spec.backend, spec.max_cost_usd)?;
        self.exec.plan(&opts, &spec.force)
    }

    /// Checks the request, plans it (so a bad project or scene fails here, and the cost is known
    /// before anything runs) and starts the build on its own thread. Returns the job's status.
    pub fn submit(&self, spec: &JobSpec) -> Result<Value, Error> {
        if spec.backend.is_none() && !spec.dry_run {
            return Err(Error::new(
                ErrorKind::InvalidRequest,
                "backend is required: \"local\" or \"cloud\" (cloud sends data to the provider and may cost money)",
            ));
        }
        let (project, _) = self.registry.resolve(spec.project.as_deref())?;
        let project = project.to_string();
        let opts = self
            .registry
            .options(Some(&project), spec.backend, spec.max_cost_usd)?;
        let plan = self.exec.plan(&opts, &spec.force)?;
        if let Some(s) = &spec.scene {
            if plan.entry(s).is_none() {
                return Err(Error::new(
                    ErrorKind::InvalidRequest,
                    format!("unknown scene {s:?}"),
                ));
            }
        }

        let id = format!("job-{}", self.next.fetch_add(1, Ordering::SeqCst));
        let job = Arc::new(Job {
            id: id.clone(),
            project: project.clone(),
            backend: spec.backend,
            dry_run: spec.dry_run,
            cost_estimate: cost_estimate(&plan),
            cancel: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(Inner {
                state: JobState::Running,
                events: Vec::new(),
                result: None,
                error: None,
            }),
        });
        {
            let mut jobs = lock(&self.jobs);
            if jobs
                .values()
                .any(|j| j.project == project && !lock(&j.inner).state.is_finished())
            {
                return Err(Error::new(
                    ErrorKind::Busy,
                    format!("project {project:?} already has a running job"),
                ));
            }
            let finished: Vec<String> = jobs
                .iter()
                .filter(|(_, j)| lock(&j.inner).state.is_finished())
                .map(|(k, _)| k.clone())
                .collect();
            for k in finished
                .iter()
                .take(finished.len().saturating_sub(KEEP_FINISHED))
            {
                jobs.remove(k);
            }
            jobs.insert(id, job.clone());
        }

        let req = ApplyRequest {
            force: spec.force.clone(),
            only: spec.scene.clone(),
            dry_run: spec.dry_run,
            retry_unclear: spec.retry_unclear,
            cancel: Some(job.cancel.clone()),
            progress: Some({
                let job = job.clone();
                Arc::new(move |line: &str| {
                    let mut i = lock(&job.inner);
                    if i.events.len() >= KEEP_EVENTS {
                        i.events.remove(0);
                    }
                    i.events.push(line.to_string());
                })
            }),
        };
        let (exec, worker) = (self.exec.clone(), job.clone());
        std::thread::Builder::new()
            .name(format!("imgen-{}", job.id))
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    exec.apply(&opts, req)
                }))
                .unwrap_or_else(|_| Err(Error::new(ErrorKind::Internal, "the job panicked")));
                finish(&worker, res);
            })
            .map_err(|e| Error::new(ErrorKind::Internal, format!("cannot start a thread: {e}")))?;
        Ok(job.snapshot())
    }

    pub fn status(&self, id: &str) -> Result<Value, Error> {
        Ok(self.find(id)?.snapshot())
    }

    pub fn list(&self) -> Vec<Value> {
        lock(&self.jobs).values().map(|j| j.snapshot()).collect()
    }

    /// Asks a running job to stop after the poll in progress. Returns its status; a finished job
    /// is left as it is.
    pub fn cancel(&self, id: &str) -> Result<Value, Error> {
        let job = self.find(id)?;
        if !lock(&job.inner).state.is_finished() {
            job.cancel.store(true, Ordering::SeqCst);
        }
        Ok(job.snapshot())
    }

    fn find(&self, id: &str) -> Result<Arc<Job>, Error> {
        lock(&self.jobs)
            .get(id)
            .cloned()
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("no such job {id:?}")))
    }
}

fn finish(job: &Job, res: Result<Outcome, Error>) {
    let cancelled = job.cancel.load(Ordering::SeqCst);
    let mut i = lock(&job.inner);
    match res {
        Ok(o) => {
            i.state = match o.exit_code {
                0 => JobState::Succeeded,
                1 => JobState::Failed,
                _ if cancelled => JobState::Cancelled,
                _ => JobState::Incomplete,
            };
            i.result = Some(o.to_json());
        }
        Err(e) => {
            i.state = JobState::Failed;
            i.error = Some(e);
        }
    }
}
