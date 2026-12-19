//! The `imgen` command line: argument parsing, choosing the backend, running the command.
//! Not part of the library API (`feature = "cli"`).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Parser;
use reqwest::Client;

use crate::api::{local_runtime, replicate_runtime};
use crate::backend::fal::FalBackend;
use crate::backend::gemini::GeminiBackend;
use crate::backend::higgsfield::HiggsfieldBackend;
use crate::backend::replicate::ReplicateBackend;
use crate::backend::segmind::SegmindBackend;
use crate::backend::{
    run_job_with_consent, BackendError, Capabilities, GenerationRequest, ImageBackend, JobHandle,
    JobStatus, Locality, OutputFormat, PollOptions, Provider,
};
use crate::batch::{build_jobs, check_unknown_fields, model_for, provider_for, request_for};
use crate::cli::{Cli, Command};
use crate::project::build_cmd::{self, ApplyArgs, GenerateArgs, Io, PlanArgs};
use crate::project::review_cmd;
use crate::security::{ensure_egress, missing_secret, redact, secrets, CloudConsent, SecretStore};

/// Choosing the prompt or batch mode (`--provider`, `--model`) is the explicit provider choice.
const CONSENT: CloudConsent = CloudConsent::ExplicitProvider;

/// How long a job of `provider` may take. Gemini answers in the submit call itself, so its
/// limit is the HTTP client's timeout in [`AnyBackend::open`].
fn poll(provider: Provider) -> PollOptions {
    match provider {
        Provider::Replicate | Provider::Gemini => PollOptions {
            interval: Duration::from_secs(2),
            timeout: Duration::from_secs(120),
        },
        Provider::Higgsfield | Provider::Fal | Provider::Segmind => PollOptions {
            interval: Duration::from_secs(3),
            timeout: Duration::from_secs(300),
        },
    }
}

/// One of the cloud backends of the prompt and batch modes.
enum AnyBackend {
    Replicate(ReplicateBackend),
    Gemini(GeminiBackend),
    Higgsfield(HiggsfieldBackend),
    Fal(FalBackend),
    Segmind(SegmindBackend),
}

impl AnyBackend {
    /// Open the backend of `provider` with its credentials from the environment.
    fn open(provider: Provider) -> Result<Self> {
        let secret = |name: &str| -> Result<String> {
            Ok(secrets()
                .get(name)
                .with_context(|| missing_secret(name))?
                .expose()
                .to_string())
        };
        // Gemini returns the image in the response to one long request (4K and 8K take minutes).
        let timeout = match provider {
            Provider::Gemini => Duration::from_secs(300),
            Provider::Replicate | Provider::Higgsfield | Provider::Fal | Provider::Segmind => {
                Duration::from_secs(30)
            }
        };
        let client = Client::builder()
            .timeout(timeout)
            .build()
            .context("Failed to build HTTP client")?;
        Ok(match provider {
            Provider::Replicate => Self::Replicate(ReplicateBackend::new(
                client,
                secret("REPLICATE_API_TOKEN")?,
            )),
            Provider::Gemini => Self::Gemini(GeminiBackend::new(client, secret("GEMINI_API_KEY")?)),
            Provider::Higgsfield => Self::Higgsfield(HiggsfieldBackend::new(
                client,
                secret("HF_API_KEY_ID")?,
                secret("HF_API_KEY_SECRET")?,
            )),
            Provider::Fal => Self::Fal(FalBackend::new(client, secret("FAL_KEY")?)),
            Provider::Segmind => {
                Self::Segmind(SegmindBackend::new(client, secret("SEGMIND_API_KEY")?))
            }
        })
    }
}

macro_rules! each_backend {
    ($self:expr, |$b:ident| $body:expr) => {
        match $self {
            AnyBackend::Replicate($b) => $body,
            AnyBackend::Gemini($b) => $body,
            AnyBackend::Higgsfield($b) => $body,
            AnyBackend::Fal($b) => $body,
            AnyBackend::Segmind($b) => $body,
        }
    };
}

impl ImageBackend for AnyBackend {
    fn name(&self) -> &'static str {
        each_backend!(self, |b| b.name())
    }

    fn version(&self) -> &str {
        each_backend!(self, |b| b.version())
    }

    fn locality(&self) -> Locality {
        each_backend!(self, |b| b.locality())
    }

    async fn capabilities(&self, model: &str) -> Result<Capabilities, BackendError> {
        each_backend!(self, |b| b.capabilities(model).await)
    }

    async fn submit(&self, req: &GenerationRequest) -> Result<JobHandle, BackendError> {
        each_backend!(self, |b| b.submit(req).await)
    }

    async fn status(&self, handle: &JobHandle) -> Result<JobStatus, BackendError> {
        each_backend!(self, |b| b.status(handle).await)
    }

    async fn fetch_output(&self, output_url: &str) -> Result<Vec<u8>, BackendError> {
        each_backend!(self, |b| b.fetch_output(output_url).await)
    }
}

/// Entry point of the `imgen` binary: runs the command line and exits the process.
pub async fn main() {
    match run().await {
        Ok(0) => {}
        Ok(code) => std::process::exit(i32::from(code)),
        Err(e) => {
            // Same output as returning the error from `main` (Debug with cause chain), redacted.
            eprintln!("Error: {}", redact(&format!("{e:?}")));
            std::process::exit(1);
        }
    }
}

/// Runs `$body` with the runtime of the backend the arguments chose.
macro_rules! with_runtime {
    ($common:expr, |$rt:ident| $body:expr) => {
        if build_cmd::is_local($common) {
            let $rt = local_runtime($common)?;
            $body
        } else {
            let $rt = replicate_runtime();
            $body
        }
    };
}

fn plan_cmd(args: &PlanArgs, io: &mut Io) -> Result<u8> {
    with_runtime!(&args.common, |rt| build_cmd::run_plan(args, &rt, io))
}

async fn apply_cmd(args: &ApplyArgs, io: &mut Io<'_>) -> Result<u8> {
    with_runtime!(&args.common, |rt| build_cmd::run_apply(args, &rt, io).await)
}

async fn generate_cmd(args: &GenerateArgs, io: &mut Io<'_>) -> Result<u8> {
    with_runtime!(&args.common, |rt| build_cmd::run_generate(args, &rt, io)
        .await)
}

#[cfg(feature = "http-api")]
async fn serve(args: &crate::cli::ServeArgs) -> Result<()> {
    use crate::api::jobs::JobManager;
    use crate::api::DefaultExecutor;

    let manager = std::sync::Arc::new(JobManager::new(
        std::sync::Arc::new(DefaultExecutor),
        args.service.registry()?,
    ));
    // Environment only: a token opens the API beyond loopback, so it must be set deliberately.
    let token = crate::security::EnvSecrets
        .get("IMGEN_API_TOKEN")
        .map(|t| t.expose().to_string());
    let server = crate::http::Server::bind(args.bind, manager, token).await?;
    eprintln!(
        "imgen API on http://{} ({})",
        server.local_addr(),
        if server.requires_auth() {
            "bearer token required"
        } else {
            "loopback only, no token"
        }
    );
    tokio::select! {
        () = server.run() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}

#[cfg(feature = "mcp")]
async fn mcp(args: &crate::cli::ServiceArgs) -> Result<()> {
    use crate::api::jobs::JobManager;
    use crate::api::DefaultExecutor;

    let manager = std::sync::Arc::new(JobManager::new(
        std::sync::Arc::new(DefaultExecutor),
        args.registry()?,
    ));
    eprintln!(
        "imgen mcp: serving {} project(s) over stdio",
        manager.registry().ids().len()
    );
    // stdin is read on a thread of its own: the loop blocks until the client closes it.
    tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        crate::mcp::McpServer::new(manager).serve(stdin.lock(), std::io::stdout())
    })
    .await
    .context("MCP server task failed")?
    .context("MCP stdio failed")?;
    Ok(())
}

/// Returns the process exit code: `0` on success, `3` when the work finished but some of it
/// remains. Errors are the caller's `1`.
async fn run() -> Result<u8> {
    let cli = Cli::parse();
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let mut io = Io {
        out: &mut out,
        err: &mut err,
    };

    match &cli.command {
        Some(Command::Models(args)) => return crate::models::cmd::run(args).await.map(|()| 0),
        Some(Command::Validate(args)) => return crate::project::cmd::run(args).map(|()| 0),
        Some(Command::Convert(args)) => return crate::convert::run(args).map(|()| 0),
        Some(Command::Crop(args)) => return crate::crop::run(args).map(|()| 0),
        Some(Command::Layers(args)) => return crate::layers::run(args).await.map(|()| 0),
        Some(Command::Video(args)) => return crate::video::run(args).await.map(|()| 0),
        Some(Command::Init(args)) => return build_cmd::init(args, &mut io),
        Some(Command::Status(args)) => return build_cmd::run_status(args, &mut io),
        Some(Command::Plan(args)) => return plan_cmd(args, &mut io),
        Some(Command::Apply(args)) => return apply_cmd(args, &mut io).await,
        Some(Command::Generate(args)) => return generate_cmd(args, &mut io).await,
        Some(Command::Export(args)) => {
            return crate::project::export_cmd::run_export(args, &mut io)
        }
        Some(Command::Review(args)) => {
            return with_runtime!(&args.common, |rt| review_cmd::run_review(
                args, &rt, &mut io
            ))
        }
        Some(Command::Select(args)) => {
            return with_runtime!(&args.common, |rt| review_cmd::run_select(
                args, &rt, &mut io
            ))
        }
        Some(Command::Approve(args)) => {
            return with_runtime!(&args.common, |rt| review_cmd::run_approve(
                args, &rt, &mut io
            ))
        }
        Some(Command::Reject(args)) => {
            return with_runtime!(&args.common, |rt| review_cmd::run_reject(
                args, &rt, &mut io
            ))
        }
        #[cfg(feature = "http-api")]
        Some(Command::Serve(args)) => return serve(args).await.map(|()| 0),
        #[cfg(feature = "mcp")]
        Some(Command::Mcp(args)) => return mcp(args).await.map(|()| 0),
        None => {}
    }

    let jobs = build_jobs(&cli)?;
    check_unknown_fields(&jobs)?;
    // Crop names and options are checked before anything is generated (and paid for).
    let crops = crop_plans(&cli, &jobs)?;

    // Open each provider the jobs use once; a missing token fails before any request.
    let mut backends: Vec<(Provider, AnyBackend)> = Vec::new();
    for job in &jobs {
        let provider = provider_for(job, &cli);
        if !backends.iter().any(|(p, _)| *p == provider) {
            let backend = AnyBackend::open(provider)?;
            ensure_egress(backend.name(), backend.locality(), CONSENT)?;
            backends.push((provider, backend));
        }
    }
    let backend_for = |provider: Provider| {
        &backends
            .iter()
            .find(|(p, _)| *p == provider)
            .expect("opened above")
            .1
    };

    // Resolve all unique models upfront to avoid redundant API calls.
    let mut seen: Vec<(Provider, String)> = Vec::new();
    for job in &jobs {
        let key = (provider_for(job, &cli), model_for(job, &cli));
        if !seen.contains(&key) {
            eprintln!("Resolving model {} ({})…", key.1, key.0.name());
            let caps = backend_for(key.0).capabilities(&key.1).await?;
            eprintln!(
                "  version: {}…  aspect_ratio: {}  output_format: {}",
                caps.model_revision
                    .as_deref()
                    .map(|v| v.get(..12).unwrap_or(v))
                    .unwrap_or(""),
                match &caps.aspect_ratios {
                    Some(ratios) => ratios.join(", "),
                    None => "none".into(),
                },
                if caps.native_output_format {
                    "yes"
                } else {
                    "no"
                },
            );
            seen.push(key);
        }
    }

    let mut had_error = false;

    for (i, job) in jobs.iter().enumerate() {
        if jobs.len() > 1 {
            eprintln!("\n[{}/{}]", i + 1, jobs.len());
        }

        let mut req = request_for(job, &cli);
        let provider = provider_for(job, &cli);
        if let Err(e) = crate::batch::fit_to_image(&mut req, job, &cli) {
            eprintln!("Error: {e:#}");
            had_error = true;
            continue;
        }

        let saved = generate_image(backend_for(provider), &req, &job.out, poll(provider)).await;
        let result = match (saved, &crops[i]) {
            (Ok(path), Some((specs, opts))) => crate::crop::apply(&path, specs, opts).map(drop),
            (saved, _) => saved.map(drop),
        };
        if let Err(e) = result {
            eprintln!("Error: {}", redact(&format!("{e:#}")));
            had_error = true;
        }
    }

    if had_error {
        bail!("One or more jobs failed");
    }

    Ok(0)
}

/// The crops each job asks for: the job's `crops` (an empty list turns them off), else
/// `--crops`; the job's `focus`, else `--focus`.
type CropPlan = Option<(Vec<crate::crop::CropSpec>, crate::crop::CropRun)>;

fn crop_plans(cli: &Cli, jobs: &[crate::batch::PromptJob]) -> Result<Vec<CropPlan>> {
    let flags = &cli.crop;
    if flags.crops.is_empty() && jobs.iter().all(|j| j.crops.is_none()) {
        if flags.focus.is_some() || jobs.iter().any(|j| j.focus.is_some()) {
            bail!("a crop focus is set, but no crops are (--crops or \"crops\" in the job)");
        }
        return Ok(jobs.iter().map(|_| None).collect());
    }
    if flags.crop_name.is_some() && jobs.len() > 1 {
        bail!("--crop-name only works for a single image; a batch names crops after each output");
    }
    let registry = crate::crop::Registry::load(flags.crop_presets.as_deref())?;
    jobs.iter()
        .enumerate()
        .map(|(i, job)| {
            let items = job.crops.as_ref().unwrap_or(&flags.crops);
            if items.is_empty() {
                return Ok(None);
            }
            let plan = registry
                .resolve(items)
                .and_then(|specs| Ok((specs, flags.run_options(job.focus.as_deref())?)))
                .with_context(|| format!("job {} ({})", i + 1, job.out.display()))?;
            Ok(Some(plan))
        })
        .collect()
}

async fn generate_image<B: ImageBackend>(
    backend: &B,
    req: &GenerationRequest,
    out: &std::path::Path,
    poll: PollOptions,
) -> Result<std::path::PathBuf> {
    let caps = backend.capabilities(&req.model).await?;
    let result = run_job_with_consent(backend, req, &caps, poll, CONSENT).await?;
    let webp_quality = match req.output_format {
        OutputFormat::Webp { quality } => Some(quality),
        OutputFormat::Png => None,
    };
    crate::output::save_image(&result.bytes, out, webp_quality, caps.native_output_format)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::mock::MockBackend;
    use crate::build::quality::testutil::png;
    use crate::models::testutil::TempDir;

    /// The shipped example batch still runs end to end: every job reaches the backend with the
    /// request it always had and ends up as the file the batch names (CLI-002 AK-01).
    #[tokio::test]
    async fn example_batch_runs_through_the_backend_and_writes_its_files() {
        let cli = Cli::parse_from([
            "imgen",
            "--prompt-file",
            concat!(env!("CARGO_MANIFEST_DIR"), "/prompts.example.json"),
        ]);
        let jobs = build_jobs(&cli).unwrap();
        let backend = MockBackend::instant();
        backend.set_images(vec![png(8, 8, 3)]);
        let dir = TempDir::new();
        let fast = PollOptions {
            interval: Duration::from_millis(1),
            timeout: Duration::from_secs(5),
        };
        for job in &jobs {
            let req = request_for(job, &cli);
            let out = dir.path().join(job.out.file_name().unwrap());
            generate_image(&backend, &req, &out, fast).await.unwrap();
            // "webp" is set, so each file ends in .webp whatever the batch names it.
            assert!(out.with_extension("webp").is_file(), "{}", out.display());
        }
        let sent = backend.submitted();
        assert_eq!(sent.len(), jobs.len());
        assert_eq!(sent[1].width, 1920);
        assert_eq!(sent[2].model, "black-forest-labs/flux-schnell");
    }

    /// Crops are resolved per job before anything is generated: the job's list wins, an empty
    /// list turns them off, and a typo fails the whole run up front.
    #[test]
    fn crop_plans_are_checked_before_generation() {
        let dir = TempDir::new();
        let batch = dir.path().join("b.json");
        std::fs::write(
            &batch,
            r#"[{"prompt":"a","out":"a.png"},
                {"prompt":"b","out":"b.png","crops":"pin","focus":"top"},
                {"prompt":"c","out":"c.png","crops":[]}]"#,
        )
        .unwrap();
        let file = batch.to_str().unwrap();
        let plans_for = |extra: &[&str]| {
            let mut args = vec!["imgen", "--prompt-file", file];
            args.extend_from_slice(extra);
            let cli = Cli::parse_from(args);
            crop_plans(&cli, &build_jobs(&cli).unwrap())
        };

        let plans = plans_for(&["--crops", "web-seo", "--crop-presets", "/dev/null"]).unwrap();
        let names = |i: usize| -> Vec<String> {
            plans[i].as_ref().map_or(vec![], |(s, _)| {
                s.iter().map(|s| s.preset.name.clone()).collect()
            })
        };
        assert_eq!(names(0), ["og", "16x9", "4x3", "1x1"]);
        assert_eq!(names(1), ["pin"]);
        assert_eq!(plans[1].as_ref().unwrap().1.focus.y, 0.0);
        assert!(plans[2].is_none());

        let e = plans_for(&["--crops", "og,typo", "--crop-presets", "/dev/null"]).unwrap_err();
        assert!(format!("{e:#}").contains("typo"), "{e:#}");
        let e = plans_for(&["--crops", "og", "--crop-name", "x"]).unwrap_err();
        assert!(e.to_string().contains("single image"), "{e}");

        let cli = Cli::parse_from(["imgen", "x", "--focus", "top"]);
        let e = crop_plans(&cli, &build_jobs(&cli).unwrap()).unwrap_err();
        assert!(e.to_string().contains("no crops"), "{e}");
        let cli = Cli::parse_from(["imgen", "x"]);
        assert_eq!(
            crop_plans(&cli, &build_jobs(&cli).unwrap()).unwrap(),
            [None]
        );
    }

    // ---- the local backend through the CLI (RTE-001), against the fake worker engine ----

    fn have_python() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// A project with one reference scene whose model is `auto`, a catalog with a text-only and
    /// a reference-capable local model (installed in a throw-away store) and the CLI arguments.
    struct LocalEnv {
        dir: TempDir,
        store: TempDir,
    }

    impl LocalEnv {
        fn new(size: (u32, u32), weights_gib: u64) -> Self {
            let (dir, store) = (TempDir::new(), TempDir::new());
            std::fs::create_dir(dir.path().join("refs")).unwrap();
            std::fs::write(dir.path().join("refs/elin.png"), png(4, 4, 1)).unwrap();
            std::fs::write(
                dir.path().join("imgen.yaml"),
                format!(
                    "schema_version: 1\nproject: {{ id: t, default_profile: p }}\n\
                     profiles:\n  - {{ id: p, model: auto, width: {}, height: {} }}\n\
                     assets:\n  - {{ id: elin, kind: figure, description: Elin, \
                     references: [{{ path: refs/elin.png }}] }}\n\
                     scenes:\n  - {{ id: a, prompt: Elin, assets: [elin] }}\n\
                     outputs:\n  - {{ id: o, dir: output, format: png }}\n",
                    size.0, size.1
                ),
            )
            .unwrap();
            let model = |id: &str, refs: u32, gib: u64| {
                format!(
                    r#"{{"id":"{id}","revision":"r1","backend":"local-worker",
                    "capabilities":{{"max_references":{refs}}},
                    "limits":{{"min_side":64,"max_side":8192}},
                    "license":{{"spdx":"LicenseRef-fixture"}},
                    "source":{{"url":"https://example.invalid/m"}},
                    "files":[{{"path":"w","sha256":"{}","size":{}}}],"fixture":true}}"#,
                    "0".repeat(64),
                    gib * (1 << 30)
                )
            };
            std::fs::write(
                dir.path().join("imgen.catalog.json"),
                format!(
                    r#"{{"schema_version":1,"catalog_revision":"t","models":[{},{}]}}"#,
                    model("fixture/local-text", 0, 1),
                    model("fixture/local-ref", 2, weights_gib)
                ),
            )
            .unwrap();
            for id in ["fixture__local-text", "fixture__local-ref"] {
                let m = store.path().join(id).join("r1");
                std::fs::create_dir_all(&m).unwrap();
                let name = id.replace("__", "/");
                std::fs::write(
                    m.join(".imgen-model.json"),
                    format!(r#"{{"managed_by":"imgen","id":"{name}","revision":"r1"}}"#),
                )
                .unwrap();
            }
            Self { dir, store }
        }

        fn args(&self, command: &str, extra: &[&str]) -> Vec<String> {
            let script = concat!(env!("CARGO_MANIFEST_DIR"), "/worker/imgen_worker.py");
            let mut v: Vec<String> = [
                "imgen",
                command,
                self.dir.path().to_str().unwrap(),
                "--backend",
                "local",
                "--worker",
                script,
                "--engine",
                "fake",
                "--models-dir",
                self.store.path().to_str().unwrap(),
                "--memory-profile",
                "unified16",
                "--hardware",
                "test-hw",
                "--json",
            ]
            .map(String::from)
            .to_vec();
            v.extend(extra.iter().map(|s| s.to_string()));
            v
        }

        async fn run(&self, command: &str, extra: &[&str]) -> (u8, serde_json::Value) {
            let cli = Cli::parse_from(self.args(command, extra));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut io = Io {
                out: &mut out,
                err: &mut err,
            };
            let code = match &cli.command {
                Some(Command::Plan(a)) => plan_cmd(a, &mut io).unwrap(),
                Some(Command::Apply(a)) => apply_cmd(a, &mut io).await.unwrap(),
                _ => unreachable!(),
            };
            (
                code,
                serde_json::from_slice(&out).expect("stdout is one JSON document"),
            )
        }
    }

    #[tokio::test]
    async fn local_backend_runs_through_the_cli_and_routes_to_a_reference_model() {
        if !have_python() {
            eprintln!("SKIPPED: python3 not available (fake worker needs it)");
            return;
        }
        let e = LocalEnv::new((512, 288), 1);
        let (code, plan) = e.run("plan", &[]).await;
        assert_eq!(code, 0);
        assert_eq!(plan["entries"][0]["status"], "create");
        assert_eq!(plan["entries"][0]["route"]["chosen"], "fixture/local-ref");
        assert!(!e.dir.path().join("output").exists(), "plan writes nothing");

        let (code, done) = e.run("apply", &[]).await;
        assert_eq!(code, 0, "{done}");
        assert_eq!(done["submitted"], 1);
        let img = image::open(e.dir.path().join("output/a.png")).unwrap();
        assert_eq!((img.width(), img.height()), (512, 288));

        let (code, again) = e.run("apply", &[]).await;
        assert_eq!((code, &again["submitted"]), (0, &serde_json::json!(0)));
        // The worker's files are registered, not left behind unknown.
        let state = std::fs::read_to_string(e.dir.path().join(".imgen/state.json")).unwrap();
        assert!(state.contains(".imgen/worker/"), "{state}");
    }

    #[tokio::test]
    async fn downscale_needs_explicit_consent_and_keeps_the_aspect_ratio() {
        if !have_python() {
            eprintln!("SKIPPED: python3 not available (fake worker needs it)");
            return;
        }
        // 4096x2304 with a 6 GiB model does not fit 16 GB unified memory (12 GiB usable).
        let e = LocalEnv::new((4096, 2304), 6);
        let (code, refused) = e.run("apply", &[]).await;
        assert_eq!(code, 3, "blocked, nothing was run: {refused}");
        let why = refused["scenes"][0]["reasons"].to_string();
        assert!(
            why.contains("budget") && why.contains("allow adjusting"),
            "{why}"
        );
        assert_eq!(refused["submitted"], 0);
        assert!(!e.dir.path().join("output/a.png").exists());

        let (code, ok) = e.run("apply", &["--allow-downscale"]).await;
        assert_eq!(code, 0, "{ok}");
        let img = image::open(e.dir.path().join("output/a.png")).unwrap();
        assert!(img.width() < 4096 && img.height() < 2304);
        let ratio = f64::from(img.width()) / f64::from(img.height());
        assert!((ratio - 16.0 / 9.0).abs() < 0.02, "{ratio}");
    }
}
