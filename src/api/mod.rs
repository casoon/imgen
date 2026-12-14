//! The application API: plan and apply a project without a command line.
//!
//! Everything here takes plain structs ([`Options`], [`ApplyRequest`]) and returns data
//! ([`Plan`], [`Outcome`]); nothing parses arguments, prints or exits. The `imgen` binary, the
//! local HTTP API and the MCP server call these functions.
//!
//! ```no_run
//! use imgen::api::{self, Options, Runtime};
//! # async fn demo(rt: Runtime<impl imgen::backend::ImageBackend>) -> Result<(), api::Error> {
//! let opts = Options::new("my-project");
//! let plan = api::plan(&opts, &rt, &[])?;
//! println!("{} job(s) to run", plan.entries.iter().map(|e| e.jobs.len()).sum::<usize>());
//! let outcome = api::apply(&opts, &rt, api::ApplyRequest::default()).await?;
//! println!("exit code {}", outcome.exit_code);
//! # Ok(()) }
//! ```
//!
//! # Errors
//!
//! Every function returns [`Error`]: an [`ErrorKind`] to branch on and a redacted message. A job
//! that fails inside a run is not an `Err`: [`apply`] returns an [`Outcome`] whose report holds a
//! [`SceneOutcome::Failed`] per scene and `exit_code` 1. `Err` means nothing was started (bad
//! request, invalid project, cloud not approved) or the project state could not be written.
//!
//! # Cancellation
//!
//! Set the flag in [`ApplyRequest::cancel`]. The run stops after the poll in progress, marks the
//! running job cancelled and reports [`SceneOutcome::Cancelled`] (exit code 3). A provider job
//! that was already submitted may still finish on the provider side; the contract has no remote
//! cancel. The next `apply` continues from the persisted state.
//!
//! # Progress
//!
//! [`ApplyRequest::progress`] is called from the thread that runs the build with one redacted,
//! human-readable line per event while the run is going. The same lines are in
//! [`ApplyReport::events`] afterwards. The lines are for people and logs; do not parse them.

mod artifacts;
mod error;
mod executor;
pub mod jobs;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::backend::ImageBackend;
use crate::project::build_cmd::{self, BuildRequest, CommonArgs};

pub use crate::build::apply::{ApplyReport, ProgressFn, SceneOutcome};
pub use crate::build::plan::{Estimate, Plan, PlanEntry, Status};
pub use crate::local::cli::LocalArgs as LocalOptions;
pub use crate::project::build_cmd::{Mode, Runtime};
pub use artifacts::{artifact_file, artifacts, Artifact};
pub use error::{Error, ErrorKind};
pub use executor::{executor_from, DefaultExecutor, Executor};
#[cfg(feature = "cli")]
pub(crate) use executor::{local_runtime, replicate_runtime};

/// Which backend runs the jobs.
#[derive(Debug, Clone, Default)]
pub enum BackendChoice {
    /// Plan with the manifest's models; cloud jobs only run when the manifest sets
    /// `backend.allow_cloud: true`.
    #[default]
    Manifest,
    /// This machine, through a worker.
    Local(LocalOptions),
    /// Replicate. Choosing it is the explicit approval to send data to the provider.
    Cloud,
}

/// What to build and with which data files. All paths are read as given.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Project directory or manifest file.
    pub project: PathBuf,
    /// Model catalog; default `$IMGEN_CATALOG`, `imgen.catalog.json` in the project, then
    /// `~/.imgen/catalog.json`.
    pub catalog: Option<PathBuf>,
    pub backend: BackendChoice,
    /// Measured run times; default `$IMGEN_BENCHMARKS` or `imgen.benchmarks.json`.
    pub benchmarks: Option<PathBuf>,
    /// Price list; default `$IMGEN_PRICES` or `imgen.prices.json`.
    pub prices: Option<PathBuf>,
    /// Label under which local measurements are looked up.
    pub hardware: Option<String>,
    /// Spending limit in USD; scenes that would pass it, or whose cost is unknown, are blocked.
    pub max_cost_usd: Option<f64>,
}

impl Options {
    pub fn new(project: impl Into<PathBuf>) -> Self {
        Self {
            project: project.into(),
            ..Self::default()
        }
    }

    pub(crate) fn common(&self) -> CommonArgs {
        let (backend, local) = match &self.backend {
            BackendChoice::Manifest => (None, LocalOptions::default()),
            BackendChoice::Local(l) => (Some("local".to_string()), l.clone()),
            BackendChoice::Cloud => (Some("replicate".to_string()), LocalOptions::default()),
        };
        CommonArgs {
            path: self.project.clone(),
            catalog: self.catalog.clone(),
            backend,
            local,
            benchmarks: self.benchmarks.clone(),
            prices: self.prices.clone(),
            hardware: self.hardware.clone(),
            max_cost: self.max_cost_usd,
            json: false,
        }
    }
}

/// How to run a build.
#[derive(Clone, Default)]
pub struct ApplyRequest {
    /// Scenes to regenerate regardless of the cache.
    pub force: Vec<String>,
    /// Build only this scene.
    pub only: Option<String>,
    /// Plan and stop: nothing is written or sent.
    pub dry_run: bool,
    /// Submit external jobs again although their state is unknown (the provider may charge twice).
    pub retry_unclear: bool,
    /// See "Cancellation" in the module documentation.
    pub cancel: Option<Arc<AtomicBool>>,
    /// See "Progress" in the module documentation.
    pub progress: Option<ProgressFn>,
}

/// The result of [`apply`].
#[derive(Debug)]
pub struct Outcome {
    /// What the run followed.
    pub plan: Plan,
    /// `None` for a dry run.
    pub report: Option<ApplyReport>,
    /// `0` done, `1` a job failed, `3` finished but work remains (blocked, pending, unresolved
    /// or cancelled scenes).
    pub exit_code: u8,
}

impl Outcome {
    /// The document `imgen apply --json` prints.
    pub fn to_json(&self) -> serde_json::Value {
        match &self.report {
            Some(r) => build_cmd::build_json(&self.plan, r, self.exit_code),
            None => {
                let mut v = build_cmd::plan_json(&self.plan);
                v["dry_run"] = serde_json::json!(true);
                v
            }
        }
    }
}

/// Shows what a build would do. Writes and sends nothing and needs no credentials.
pub fn plan<B: ImageBackend>(
    opts: &Options,
    rt: &Runtime<B>,
    force: &[String],
) -> Result<Plan, Error> {
    Ok(build_cmd::plan_only(&opts.common(), rt, force)?)
}

/// Plans and builds. See the module documentation for errors, cancellation and progress.
pub async fn apply<B: ImageBackend>(
    opts: &Options,
    rt: &Runtime<B>,
    req: ApplyRequest,
) -> Result<Outcome, Error> {
    let common = opts.common();
    let done = build_cmd::execute(
        &BuildRequest {
            common: &common,
            force: req.force,
            only: req.only,
            dry_run: req.dry_run,
            retry_unclear: req.retry_unclear,
            cancel: req.cancel,
            progress: req.progress,
        },
        rt,
    )
    .await?;
    Ok(Outcome {
        plan: done.plan,
        report: done.report,
        exit_code: done.code,
    })
}

/// The catalog's models as JSON (id, revision, backend, capabilities, limits, license).
/// `project` only helps to find the catalog.
pub fn models(project: Option<&Path>, catalog: Option<&Path>) -> Result<serde_json::Value, Error> {
    Ok(build_cmd::models_json(project, catalog)?)
}

/// Fixtures for the tests of the servers: a project on disk and a job manager whose backend is
/// the in-memory mock.
#[cfg(all(test, any(feature = "http-api", feature = "mcp")))]
pub(crate) mod testkit {
    use std::time::Duration;

    use super::jobs::{JobManager, Registry};
    use super::{executor_from, LocalOptions, Runtime};
    use crate::backend::mock::MockBackend;
    use crate::backend::PollOptions;
    use crate::build::quality::testutil::png;
    use crate::models::testutil::TempDir;

    pub const MANIFEST: &str = "schema_version: 1
project: { id: demo, default_profile: draft }
profiles:
  - { id: draft, model: fixture/with-references, width: 1024, height: 576 }
scenes:
  - { id: harbor, prompt: A small harbor town at dawn }
  - { id: lighthouse, prompt: A lighthouse in a storm }
outputs:
  - { id: images, dir: output, format: png }
";

    pub fn project() -> TempDir {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("imgen.yaml"), MANIFEST).unwrap();
        dir
    }

    pub fn registry(project: &TempDir) -> Registry {
        let mut r = Registry::new(
            Some(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("fixtures/models/catalog.fixture.json"),
            ),
            // A fixed budget profile: automatic detection exists for macOS only, and tests must
            // behave the same on every OS.
            LocalOptions {
                memory_profile: Some("unified16".into()),
                ..LocalOptions::default()
            },
            None,
            None,
            None,
        );
        r.register(project.path()).unwrap();
        r
    }

    /// Every job finishes at once with a flat PNG, or, with `hang`, never finishes by itself
    /// (it runs until it is cancelled).
    pub fn manager(project: &TempDir, hang: bool) -> JobManager {
        build(project, hang, false)
    }

    #[cfg(feature = "mcp")]
    /// Like [`manager`], but the backend counts as a cloud backend with no known prices.
    pub fn cloud_manager(project: &TempDir) -> JobManager {
        build(project, false, true)
    }

    fn build(project: &TempDir, hang: bool, cloud: bool) -> JobManager {
        let exec = executor_from(move |_| {
            Ok(Runtime {
                open: Box::new(move |_| {
                    let b = if hang {
                        MockBackend::new(vec![])
                    } else {
                        MockBackend::instant()
                    };
                    let mut b = b;
                    if cloud {
                        b.set_locality(crate::backend::Locality::Cloud);
                    }
                    b.set_images(vec![png(1024, 576, 1), png(1024, 576, 2)]);
                    Ok(b)
                }),
                poll: PollOptions {
                    interval: Duration::from_millis(2),
                    timeout: Duration::from_secs(30),
                },
                retry_delay: Duration::from_millis(1),
            })
        });
        JobManager::new(std::sync::Arc::new(exec), registry(project))
    }
}
