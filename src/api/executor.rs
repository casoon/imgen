use std::marker::PhantomData;
use std::time::Duration;

use anyhow::Context;
use reqwest::Client;

use super::{apply, plan, ApplyRequest, BackendChoice, Error, ErrorKind, Options, Outcome, Plan};
use crate::backend::replicate::ReplicateBackend;
use crate::backend::{ImageBackend, PollOptions};
use crate::local::backend::LocalBackend;
use crate::local::cli::LOCAL_POLL;
use crate::project::build_cmd::{self, CommonArgs, Mode, Runtime};
use crate::security::{missing_secret, secrets, SecretStore};

const POLL: PollOptions = PollOptions {
    interval: Duration::from_secs(2),
    timeout: Duration::from_secs(120),
};

/// The Replicate backend for the project commands. Planning needs no token; submitting does.
pub(crate) fn replicate_runtime() -> Runtime<ReplicateBackend> {
    Runtime {
        open: Box::new(|mode| {
            let token = match mode {
                Mode::Plan => String::new(),
                Mode::Submit => secrets()
                    .get("REPLICATE_API_TOKEN")
                    .with_context(|| missing_secret("REPLICATE_API_TOKEN"))?
                    .expose()
                    .to_string(),
            };
            let client = Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .context("Failed to build HTTP client")?;
            Ok(ReplicateBackend::new(client, token))
        }),
        poll: POLL,
        retry_delay: Duration::from_secs(2),
    }
}

/// The local backend for the project commands (`--backend local`). Planning needs no worker.
pub(crate) fn local_runtime(common: &CommonArgs) -> anyhow::Result<Runtime<LocalBackend>> {
    let (project, catalog) = build_cmd::load(common)?;
    let (root, local) = (project.root, common.local.clone());
    Ok(Runtime {
        open: Box::new(move |mode| local.backend(&root, &catalog, mode == Mode::Submit)),
        poll: PollOptions {
            interval: LOCAL_POLL.0,
            timeout: LOCAL_POLL.1,
        },
        retry_delay: Duration::from_secs(2),
    })
}

/// Plans and builds for callers that cannot be generic over the backend (the servers, the job
/// manager). Both methods block: run [`Executor::apply`] on its own thread, not on an async
/// executor thread.
pub trait Executor: Send + Sync + 'static {
    fn plan(&self, opts: &Options, force: &[String]) -> Result<Plan, Error>;
    fn apply(&self, opts: &Options, req: ApplyRequest) -> Result<Outcome, Error>;
}

/// An [`Executor`] over the backend a function opens for the given options.
struct RuntimeExecutor<F, B>(F, PhantomData<fn() -> B>);

/// Builds an [`Executor`] from a function that opens the [`Runtime`] for the given options.
/// The function runs on every call, on the calling thread.
pub fn executor_from<B, F>(open: F) -> impl Executor
where
    B: ImageBackend + 'static,
    F: Fn(&Options) -> Result<Runtime<B>, Error> + Send + Sync + 'static,
{
    RuntimeExecutor(open, PhantomData)
}

impl<F, B> Executor for RuntimeExecutor<F, B>
where
    B: ImageBackend + 'static,
    F: Fn(&Options) -> Result<Runtime<B>, Error> + Send + Sync + 'static,
{
    fn plan(&self, opts: &Options, force: &[String]) -> Result<Plan, Error> {
        plan(opts, &(self.0)(opts)?, force)
    }

    fn apply(&self, opts: &Options, req: ApplyRequest) -> Result<Outcome, Error> {
        let rt = (self.0)(opts)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::new(ErrorKind::Internal, e.to_string()))?;
        runtime.block_on(apply(opts, &rt, req))
    }
}

/// The real backends: [`BackendChoice::Local`] runs through the worker, everything else plans
/// and runs against Replicate (which needs `REPLICATE_API_TOKEN` and, unless the choice is
/// [`BackendChoice::Cloud`], `backend.allow_cloud` in the manifest).
pub struct DefaultExecutor;

impl Executor for DefaultExecutor {
    fn plan(&self, opts: &Options, force: &[String]) -> Result<Plan, Error> {
        match &opts.backend {
            BackendChoice::Local(_) => plan(opts, &local_runtime(&opts.common())?, force),
            _ => plan(opts, &replicate_runtime(), force),
        }
    }

    fn apply(&self, opts: &Options, req: ApplyRequest) -> Result<Outcome, Error> {
        match &opts.backend {
            BackendChoice::Local(_) => {
                executor_from(|o| Ok(local_runtime(&o.common())?)).apply(opts, req)
            }
            _ => executor_from(|_| Ok(replicate_runtime())).apply(opts, req),
        }
    }
}
