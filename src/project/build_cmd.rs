//! The project commands `init`, `plan`, `apply`, `generate` and `status` (CLI-001).
//!
//! The commands are generic over the backend and write to the `Io` they are given: results go
//! to `out`, progress and notes to `err`. `--json` prints exactly one JSON document on `out` and
//! nothing else, so it can be piped. The binary opens the real backend through [`Runtime`]; the
//! tests hand in a mock, which does not exist in a release build.
//!
//! Exit codes (see `docs/reference/cli.md`): `0` done, `1` error or failed job, `3` finished but
//! work remains (blocked, pending, unresolved or cancelled scenes). `2` is clap's usage error.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::json;

use super::Project;
use crate::backend::{ImageBackend, PollOptions};
use crate::build::apply::{apply, ApplyOptions, ApplyReport, ProgressFn, SceneOutcome};
use crate::build::plan::{plan, Estimate, Plan, PlanOptions, Status};
use crate::build::state::JobState;
use crate::build::{BackendInfo, BuildError, Workspace};
use crate::estimate::{hardware_label, Benchmarks, Estimator, PriceTable};
use crate::local::cli::LocalArgs;
use crate::models::catalog::Catalog;
use crate::project::DEFAULT_MODEL;
use crate::security::{redact, CloudConsent};

pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILED: u8 = 1;
pub const EXIT_INCOMPLETE: u8 = 3;

const CATALOG_NAME: &str = "imgen.catalog.json";
const IGNORE_LINE: &str = ".imgen/";

/// Where results and progress go.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

/// What the caller needs the backend for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Planning only: no request leaves the machine, so no credentials are needed.
    Plan,
    /// Jobs will be submitted.
    Submit,
}

/// How the commands get their backend, and how they poll it.
pub struct Runtime<B> {
    pub open: Box<dyn Fn(Mode) -> Result<B>>,
    pub poll: PollOptions,
    pub retry_delay: Duration,
}

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

/// Create an example project: manifest, model catalog entry and a `.gitignore` line.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct InitArgs {
    /// Project directory (created if missing).
    #[cfg_attr(feature = "cli", arg(value_name = "DIR", default_value = "."))]
    pub dir: PathBuf,

    /// Model for the example profile.
    #[cfg_attr(feature = "cli", arg(long, default_value = DEFAULT_MODEL))]
    pub model: String,
}

#[derive(Debug, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct CommonArgs {
    /// Project directory or manifest file.
    #[cfg_attr(feature = "cli", arg(value_name = "PROJECT", default_value = "."))]
    pub path: PathBuf,

    /// Model catalog [default: $IMGEN_CATALOG, ./imgen.catalog.json, ~/.imgen/catalog.json].
    #[cfg_attr(feature = "cli", arg(long, value_name = "FILE"))]
    pub catalog: Option<PathBuf>,

    /// Backend for this run: `local` (this machine, through a worker) or `replicate` (cloud;
    /// choosing it is the explicit provider choice). Without it the cloud backend is planned but
    /// only runs when the manifest sets `backend.allow_cloud: true`.
    #[cfg_attr(feature = "cli", arg(long, value_name = "NAME", value_parser = ["local", "replicate"]))]
    pub backend: Option<String>,

    #[cfg_attr(feature = "cli", command(flatten))]
    pub local: LocalArgs,

    /// Measured run times [default: $IMGEN_BENCHMARKS or imgen.benchmarks.json in the project].
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "FILE", help_heading = "Estimates")
    )]
    pub benchmarks: Option<PathBuf>,

    /// Price list for cloud costs [default: $IMGEN_PRICES or imgen.prices.json in the project].
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "FILE", help_heading = "Estimates")
    )]
    pub prices: Option<PathBuf>,

    /// Label under which local measurements are looked up [default: <os>-<arch>-<memory>gb].
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "LABEL", help_heading = "Estimates")
    )]
    pub hardware: Option<String>,

    /// Spending limit of this plan in USD for backends that charge; scenes that would pass it,
    /// or whose cost is unknown, are blocked. Overrides `backend.max_cost_usd`.
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "USD", help_heading = "Estimates")
    )]
    pub max_cost: Option<f64>,

    /// Print one JSON document on stdout; progress stays on stderr.
    #[cfg_attr(feature = "cli", arg(long))]
    pub json: bool,
}

/// Show what would be built, without running anything.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct PlanArgs {
    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Plan a forced regeneration of this scene (repeatable).
    #[cfg_attr(feature = "cli", arg(long, value_name = "SCENE"))]
    pub force: Vec<String>,
}

/// Build what the plan says is needed; unchanged scenes cost nothing.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ApplyArgs {
    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Regenerate this scene regardless of the cache (repeatable).
    #[cfg_attr(feature = "cli", arg(long, value_name = "SCENE"))]
    pub force: Vec<String>,

    /// Show the plan and stop; nothing is written or sent.
    #[cfg_attr(feature = "cli", arg(long))]
    pub dry_run: bool,

    /// Submit external jobs again although their state is unknown (the provider may charge twice).
    #[cfg_attr(feature = "cli", arg(long))]
    pub retry_unclear: bool,
}

/// Build one scene.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct GenerateArgs {
    /// Scene id.
    #[cfg_attr(feature = "cli", arg(value_name = "SCENE"))]
    pub scene: String,

    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Regenerate regardless of the cache.
    #[cfg_attr(feature = "cli", arg(long))]
    pub force: bool,

    /// Show the plan and stop; nothing is written or sent.
    #[cfg_attr(feature = "cli", arg(long))]
    pub dry_run: bool,

    /// Submit external jobs again although their state is unknown (the provider may charge twice).
    #[cfg_attr(feature = "cli", arg(long))]
    pub retry_unclear: bool,
}

/// Show built scenes and unfinished jobs from the lockfile and the state.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct StatusArgs {
    /// Project directory or manifest file.
    #[cfg_attr(feature = "cli", arg(value_name = "PROJECT", default_value = "."))]
    pub path: PathBuf,

    /// Print one JSON document on stdout.
    #[cfg_attr(feature = "cli", arg(long))]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// init
// ---------------------------------------------------------------------------

fn example_manifest(model: &str) -> String {
    format!(
        r#"# imgen project. Check it with `imgen validate`, see what would run with `imgen plan`,
# build with `imgen apply`. Paths are relative to this directory.
# Reference images go under assets[].references (e.g. `- path: refs/hero.png`).
schema_version: 1

project:
  id: my-project
  default_profile: draft

defaults:
  seed: {{ rule: per_scene }}

backend:
  # Cloud backends only run with `--backend replicate` or when this is true.
  allow_cloud: false

profiles:
  - id: draft
    model: {model}
    width: 1024
    height: 576
    variants: 1

assets:
  - id: house-style
    kind: style
    description: Soft watercolor illustration with muted colors

scenes:
  - id: harbor
    prompt: A small harbor town at dawn, fishing boats at the pier
    assets: [house-style]
  - id: lighthouse
    prompt: A lighthouse on a cliff in a storm
    assets: [house-style]

outputs:
  - {{ id: images, dir: output, format: png }}
"#
    )
}

/// Catalog entry for the default model, so the example runs without a separate catalog file.
const EXAMPLE_CATALOG: &str = r#"{
  "schema_version": 1,
  "catalog_revision": "project-local",
  "models": [
    {
      "id": "black-forest-labs/flux-1.1-pro",
      "revision": "replicate-latest",
      "backend": "replicate",
      "capabilities": {
        "max_references": 0,
        "aspect_ratios": ["1:1", "16:9", "3:2", "2:3", "4:5", "5:4", "9:16", "3:4", "4:3", "custom"],
        "features": []
      },
      "limits": { "min_side": 256, "max_side": 1440 },
      "license": { "spdx": "LicenseRef-Replicate-Terms", "url": "https://replicate.com/black-forest-labs/flux-1.1-pro" },
      "source": { "url": "https://replicate.com/black-forest-labs/flux-1.1-pro" }
    }
  ]
}
"#;

pub fn init(args: &InitArgs, io: &mut Io) -> Result<u8> {
    let manifest = args.dir.join(super::MANIFEST_NAME);
    if manifest.exists() {
        bail!("{} already exists; nothing was changed", manifest.display());
    }
    let write_catalog = args.model == DEFAULT_MODEL;
    let catalog = args.dir.join(CATALOG_NAME);
    if write_catalog && catalog.exists() {
        bail!("{} already exists; nothing was changed", catalog.display());
    }
    std::fs::create_dir_all(&args.dir)
        .with_context(|| format!("Failed to create {}", args.dir.display()))?;
    std::fs::write(&manifest, example_manifest(&args.model))
        .with_context(|| format!("Failed to write {}", manifest.display()))?;
    writeln!(io.err, "Created {}", manifest.display())?;
    if write_catalog {
        std::fs::write(&catalog, EXAMPLE_CATALOG)
            .with_context(|| format!("Failed to write {}", catalog.display()))?;
        writeln!(io.err, "Created {}", catalog.display())?;
    } else {
        writeln!(
            io.err,
            "Note: model {} must be in your model catalog (--catalog or IMGEN_CATALOG).",
            args.model
        )?;
    }
    if ensure_ignored(&args.dir)? {
        writeln!(
            io.err,
            "Added {IGNORE_LINE} to .gitignore (runtime state and cache; imgen.lock is meant to be committed)"
        )?;
    }
    writeln!(
        io.err,
        "Next: imgen validate {d}, imgen plan --backend replicate {d}",
        d = args.dir.display()
    )?;
    Ok(EXIT_OK)
}

/// Make sure `.gitignore` lists `.imgen/`. Returns whether the file was changed.
fn ensure_ignored(dir: &Path) -> Result<bool> {
    let path = dir.join(".gitignore");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("Failed to read {}", path.display())),
    };
    if existing
        .lines()
        .any(|l| matches!(l.trim(), ".imgen" | ".imgen/" | "/.imgen" | "/.imgen/"))
    {
        return Ok(false);
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(IGNORE_LINE);
    text.push('\n');
    std::fs::write(&path, text).with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn home_catalog() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|h| PathBuf::from(h).join(".imgen/catalog.json"))
}

pub(crate) fn catalog_path(explicit: Option<&Path>, root: &Path) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Some(v) = std::env::var_os("IMGEN_CATALOG").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(v));
    }
    let local = root.join(CATALOG_NAME);
    if local.is_file() {
        return Ok(local);
    }
    home_catalog().context("Cannot locate a model catalog; pass --catalog")
}

pub fn load(common: &CommonArgs) -> Result<(Project, Catalog)> {
    let project = Project::load(&common.path)?;
    let path = catalog_path(common.catalog.as_deref(), &project.root)?;
    let catalog = Catalog::load(&path)?;
    Ok((project, catalog))
}

/// Choosing a cloud provider is the explicit consent; the local backend needs none.
fn consent(common: &CommonArgs) -> CloudConsent {
    if common.backend.as_deref() == Some("replicate") {
        CloudConsent::ExplicitProvider
    } else {
        CloudConsent::None
    }
}

pub fn is_local(common: &CommonArgs) -> bool {
    common.backend.as_deref() == Some("local")
}

/// A data file: the given path (which must exist), the environment variable, or `name` in the
/// project directory when it is there.
fn data_file(explicit: &Option<PathBuf>, env: &str, root: &Path, name: &str) -> Option<PathBuf> {
    explicit
        .clone()
        .or_else(|| {
            std::env::var_os(env)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| Some(root.join(name)).filter(|p| p.is_file()))
}

/// Everything a plan needs besides the project: measurements, prices, the spending limit and,
/// for the local backend, the memory limits.
pub fn plan_options(
    common: &CommonArgs,
    project: &Project,
    force: &[String],
) -> Result<PlanOptions> {
    if common.local.allow_downscale && !is_local(common) {
        return Err(BuildError::Request(
            "--allow-downscale only applies to --backend local".into(),
        )
        .into());
    }
    let benchmarks = match data_file(
        &common.benchmarks,
        "IMGEN_BENCHMARKS",
        &project.root,
        "imgen.benchmarks.json",
    ) {
        Some(p) => Benchmarks::load(&p)?,
        None => Benchmarks::default(),
    };
    let prices = match data_file(
        &common.prices,
        "IMGEN_PRICES",
        &project.root,
        "imgen.prices.json",
    ) {
        Some(p) => Some(PriceTable::load(&p)?),
        None => None,
    };
    let max_cost_usd = common.max_cost.or(project.manifest.backend.max_cost_usd);
    if max_cost_usd.is_some_and(|c| !(c.is_finite() && c >= 0.0)) {
        return Err(BuildError::Request("--max-cost must be a number of at least 0".into()).into());
    }
    Ok(PlanOptions {
        consent: Some(consent(common)),
        force: force.iter().cloned().collect(),
        estimator: Estimator {
            hardware: common.hardware.clone().unwrap_or_else(hardware_label),
            benchmarks,
            prices,
            max_cost_usd,
        },
        local: if is_local(common) {
            Some(common.local.limits()?)
        } else {
            None
        },
        ..PlanOptions::default()
    })
}

fn check_scenes(project: &Project, scenes: &[String]) -> Result<()> {
    for s in scenes {
        if !project.manifest.scenes.iter().any(|x| &x.id.value == s) {
            let known: Vec<&str> = project
                .manifest
                .scenes
                .iter()
                .map(|x| x.id.value.as_str())
                .collect();
            return Err(BuildError::Request(format!(
                "unknown scene {s:?}; the project has: {}",
                known.join(", ")
            ))
            .into());
        }
    }
    Ok(())
}

fn label(s: Status) -> &'static str {
    match s {
        Status::Create => "create",
        Status::Update => "update",
        Status::Unchanged => "unchanged",
        Status::Missing => "missing",
        Status::Blocked => "blocked",
        Status::Orphan => "orphan",
    }
}

fn seconds(e: &Estimate) -> String {
    e.seconds.map_or("unknown".into(), |s| format!("{s:.0} s"))
}

fn cost(e: &Estimate) -> String {
    e.cost_usd.map_or("unknown".into(), |c| format!("${c:.2}"))
}

fn short(s: &str) -> &str {
    s.get(..12).unwrap_or(s)
}

fn write_plan(out: &mut dyn Write, p: &Plan) -> std::io::Result<()> {
    writeln!(out, "project {}  plan {}", p.project, short(&p.fingerprint))?;
    for e in &p.entries {
        write!(out, "  {:<9} {}", label(e.status), e.scene)?;
        if let Some(o) = &e.output {
            write!(out, "  -> {o}")?;
        }
        if !e.jobs.is_empty() {
            write!(out, "  ({} job(s))", e.jobs.len())?;
        }
        writeln!(out)?;
        for r in &e.reasons {
            writeln!(out, "      {}", redact(r))?;
        }
        if let Some(r) = &e.route {
            writeln!(
                out,
                "      model {} (routed)",
                r.chosen.as_deref().unwrap_or("none")
            )?;
            for line in &r.reasons {
                writeln!(out, "        why: {}", redact(line))?;
            }
            for x in &r.rejected {
                writeln!(
                    out,
                    "        not {}: {}",
                    x.model,
                    redact(&x.reasons.join("; "))
                )?;
            }
        }
    }
    writeln!(
        out,
        "{} job(s) to run; create {}, update {}, unchanged {}, missing {}, blocked {}, orphan {}",
        p.jobs_total(),
        p.count(Status::Create),
        p.count(Status::Update),
        p.count(Status::Unchanged),
        p.count(Status::Missing),
        p.count(Status::Blocked),
        p.count(Status::Orphan)
    )?;
    writeln!(
        out,
        "estimate: time {}, cost {}",
        seconds(&p.estimate),
        cost(&p.estimate)
    )?;
    for n in &p.notes {
        writeln!(out, "note: {n}")?;
    }
    Ok(())
}

pub(crate) fn plan_json(p: &Plan) -> serde_json::Value {
    let mut v = serde_json::to_value(p).expect("plan serializes");
    v["jobs_total"] = json!(p.jobs_total());
    redact_json(v)
}

/// Reasons and messages may quote provider text; nothing secret leaves through `--json`.
fn redact_json(v: serde_json::Value) -> serde_json::Value {
    serde_json::from_str(&redact(&v.to_string())).expect("redacted JSON stays JSON")
}

fn print_json(out: &mut dyn Write, v: &serde_json::Value) -> Result<()> {
    writeln!(out, "{}", serde_json::to_string_pretty(v)?)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// plan
// ---------------------------------------------------------------------------

/// The plan, for callers that print nothing.
pub(crate) fn plan_only<B: ImageBackend>(
    common: &CommonArgs,
    rt: &Runtime<B>,
    force: &[String],
) -> Result<Plan> {
    let (project, catalog) = load(common)?;
    check_scenes(&project, force)?;
    let info = BackendInfo::of(&(rt.open)(Mode::Plan)?);
    let ws = Workspace::peek(&project)?;
    let opts = plan_options(common, &project, force)?;
    Ok(plan(&ws, &project, &catalog, &info, &opts))
}

/// The catalog's models without their file lists.
pub(crate) fn models_json(
    project: Option<&Path>,
    catalog: Option<&Path>,
) -> Result<serde_json::Value> {
    let path = match (catalog, project) {
        (Some(c), _) => c.to_path_buf(),
        (None, Some(p)) => {
            let root = if p.is_dir() {
                p
            } else {
                p.parent().unwrap_or(Path::new("."))
            };
            catalog_path(None, root)?
        }
        (None, None) => catalog_path(None, Path::new("."))?,
    };
    let catalog = Catalog::load(&path)?;
    let models: Vec<_> = catalog
        .models
        .iter()
        .map(|m| {
            let mut v = serde_json::to_value(m).expect("model entry serializes");
            if let Some(o) = v.as_object_mut() {
                o.remove("files");
            }
            v
        })
        .collect();
    Ok(redact_json(json!({
        "catalog_revision": catalog.catalog_revision,
        "models": models,
    })))
}

pub fn run_plan<B: ImageBackend>(args: &PlanArgs, rt: &Runtime<B>, io: &mut Io) -> Result<u8> {
    let p = plan_only(&args.common, rt, &args.force)?;
    if args.common.json {
        print_json(io.out, &plan_json(&p))?;
    } else {
        write_plan(io.out, &p)?;
    }
    Ok(EXIT_OK)
}

// ---------------------------------------------------------------------------
// apply / generate
// ---------------------------------------------------------------------------

pub(crate) struct BuildRequest<'a> {
    pub common: &'a CommonArgs,
    pub force: Vec<String>,
    pub only: Option<String>,
    pub dry_run: bool,
    pub retry_unclear: bool,
    pub cancel: Option<Arc<AtomicBool>>,
    pub progress: Option<ProgressFn>,
}

pub async fn run_apply<B: ImageBackend>(
    args: &ApplyArgs,
    rt: &Runtime<B>,
    io: &mut Io<'_>,
) -> Result<u8> {
    build(
        BuildRequest {
            common: &args.common,
            force: args.force.clone(),
            only: None,
            dry_run: args.dry_run,
            retry_unclear: args.retry_unclear,
            cancel: None,
            progress: None,
        },
        rt,
        io,
    )
    .await
}

pub async fn run_generate<B: ImageBackend>(
    args: &GenerateArgs,
    rt: &Runtime<B>,
    io: &mut Io<'_>,
) -> Result<u8> {
    build(
        BuildRequest {
            common: &args.common,
            force: if args.force {
                vec![args.scene.clone()]
            } else {
                Vec::new()
            },
            only: Some(args.scene.clone()),
            dry_run: args.dry_run,
            retry_unclear: args.retry_unclear,
            cancel: None,
            progress: None,
        },
        rt,
        io,
    )
    .await
}

fn outcome_parts(o: &SceneOutcome) -> (&'static str, Option<&str>) {
    match o {
        SceneOutcome::Skipped => ("skipped", None),
        SceneOutcome::Built { output } => ("built", Some(output)),
        SceneOutcome::Candidates => ("candidates", None),
        SceneOutcome::KeptApproved => ("kept_approved", None),
        SceneOutcome::Pending(m) => ("pending", Some(m)),
        SceneOutcome::Unresolved(m) => ("unresolved", Some(m)),
        SceneOutcome::Failed(m) => ("failed", Some(m)),
        SceneOutcome::Cancelled => ("cancelled", None),
    }
}

fn exit_for(p: &Plan, report: &ApplyReport, only: Option<&str>) -> u8 {
    let mut code = EXIT_OK;
    for s in &report.scenes {
        match s.outcome {
            SceneOutcome::Failed(_) => return EXIT_FAILED,
            SceneOutcome::Pending(_) | SceneOutcome::Unresolved(_) | SceneOutcome::Cancelled => {
                code = EXIT_INCOMPLETE
            }
            _ => {}
        }
    }
    let blocked = p
        .entries
        .iter()
        .filter(|e| e.status == Status::Blocked)
        .any(|e| only.is_none_or(|o| o == e.scene));
    if blocked {
        code = EXIT_INCOMPLETE;
    }
    code
}

/// What a build did: the plan it followed and, unless it was a dry run, the apply report.
pub(crate) struct Executed {
    pub plan: Plan,
    pub report: Option<ApplyReport>,
    pub code: u8,
}

/// Plans and, unless `dry_run`, applies. Prints nothing.
pub(crate) async fn execute<B: ImageBackend>(
    req: &BuildRequest<'_>,
    rt: &Runtime<B>,
) -> Result<Executed> {
    let common = req.common;
    let (project, catalog) = load(common)?;
    check_scenes(&project, &req.force)?;
    if let Some(s) = &req.only {
        check_scenes(&project, std::slice::from_ref(s))?;
    }
    let planner = (rt.open)(Mode::Plan)?;
    let info = BackendInfo::of(&planner);
    let popts = plan_options(common, &project, &req.force)?;

    if req.dry_run {
        let ws = Workspace::peek(&project)?;
        let p = plan(&ws, &project, &catalog, &info, &popts);
        return Ok(Executed {
            plan: p,
            report: None,
            code: EXIT_OK,
        });
    }

    let mut ws = Workspace::open(&project)?;
    let p = plan(&ws, &project, &catalog, &info, &popts);
    // Credentials are only needed when something is actually submitted.
    let backend = if p.jobs_total() > 0 {
        (rt.open)(Mode::Submit)?
    } else {
        planner
    };
    let mut opts = ApplyOptions::new(consent(common), rt.poll);
    opts.retry_delay = rt.retry_delay;
    opts.allow_unclear_retry = req.retry_unclear;
    opts.only = req.only.clone();
    opts.plan = popts;
    opts.cancel = req.cancel.clone();
    opts.progress = req.progress.clone();
    let report = apply(&mut ws, &project, &catalog, &backend, &p, &opts).await;
    // Stop the backend's worker in order and register the files it left in the project.
    let created = backend.finish();
    if !created.is_empty() {
        ws.commit(|s| s.artifacts.extend(created))?;
    }
    let report = report?;
    let code = exit_for(&p, &report, req.only.as_deref());
    Ok(Executed {
        plan: p,
        report: Some(report),
        code,
    })
}

/// The JSON document `--json` prints for a build (also what the servers return).
pub(crate) fn build_json(p: &Plan, report: &ApplyReport, code: u8) -> serde_json::Value {
    let scenes: Vec<_> = p
        .entries
        .iter()
        .map(|e| {
            let outcome = report.outcome(&e.scene);
            let (name, detail) = outcome.map_or(("skipped", None), outcome_parts);
            json!({
                "scene": e.scene,
                "status": e.status,
                "reasons": e.reasons,
                "outcome": name,
                "detail": detail,
            })
        })
        .collect();
    redact_json(json!({
        "project": p.project,
        "plan": p.fingerprint,
        "jobs_planned": p.jobs_total(),
        "submitted": report.submitted,
        "exit_code": code,
        "scenes": scenes,
        "events": report.events,
    }))
}

async fn build<B: ImageBackend>(
    req: BuildRequest<'_>,
    rt: &Runtime<B>,
    io: &mut Io<'_>,
) -> Result<u8> {
    let common = req.common;
    let done = execute(&req, rt).await?;
    let p = done.plan;
    let Some(report) = done.report else {
        if common.json {
            let mut v = plan_json(&p);
            v["dry_run"] = json!(true);
            print_json(io.out, &v)?;
        } else {
            write_plan(io.out, &p)?;
        }
        writeln!(io.err, "Dry run: nothing was written or sent.")?;
        return Ok(EXIT_OK);
    };
    let code = done.code;

    for e in &report.events {
        writeln!(io.err, "{e}")?;
    }
    if common.json {
        print_json(io.out, &build_json(&p, &report, code))?;
    } else {
        for e in &p.entries {
            let outcome = report.outcome(&e.scene);
            let (name, detail) = outcome.map_or(("skipped", None), outcome_parts);
            writeln!(
                io.out,
                "  {:<9} {:<16} {}{}",
                label(e.status),
                e.scene,
                name,
                detail
                    .map(|d| format!(": {}", redact(d)))
                    .unwrap_or_default()
            )?;
            if name == "skipped" && e.status == Status::Blocked {
                for r in &e.reasons {
                    writeln!(io.out, "      {}", redact(r))?;
                }
            }
        }
        writeln!(
            io.out,
            "{} request(s) submitted, {} job(s) planned",
            report.submitted,
            p.jobs_total()
        )?;
    }
    Ok(code)
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

pub fn run_status(args: &StatusArgs, io: &mut Io) -> Result<u8> {
    let project = Project::load(&args.path)?;
    let ws = Workspace::peek(&project)?;
    let known: Vec<&str> = project
        .manifest
        .scenes
        .iter()
        .map(|s| s.id.value.as_str())
        .collect();

    let scenes: Vec<_> = known
        .iter()
        .map(|id| match ws.lock.scenes.get(*id) {
            Some(l) => json!({
                "scene": id,
                "built": true,
                "approved": l.approved,
                "output": l.output.path,
                "fingerprint": l.fingerprint,
                "candidates": l.candidates.len(),
            }),
            None => json!({ "scene": id, "built": false }),
        })
        .collect();
    let orphans: Vec<&String> = ws
        .lock
        .scenes
        .keys()
        .filter(|k| !known.contains(&k.as_str()))
        .collect();

    let st = ws.state();
    let count = |s: JobState| st.jobs.iter().filter(|j| j.state == s).count();
    let attention: Vec<_> = st
        .jobs
        .iter()
        .filter(|j| {
            matches!(
                j.state,
                JobState::Queued | JobState::Running | JobState::Failed
            )
        })
        .map(|j| {
            json!({
                "key": j.key,
                "scene": j.scene,
                "state": j.state,
                "attempts": j.attempts,
                "unclear": j.unclear,
                "error": j.error,
            })
        })
        .collect();
    let jobs = json!({
        "queued": count(JobState::Queued),
        "running": count(JobState::Running),
        "succeeded": count(JobState::Succeeded),
        "failed": count(JobState::Failed),
        "cancelled": count(JobState::Cancelled),
        "needs_attention": attention,
    });
    let doc = redact_json(json!({
        "project": project.manifest.project.id.value,
        "scenes": scenes,
        "orphans": orphans,
        "jobs": jobs,
    }));

    if args.json {
        print_json(io.out, &doc)?;
        return Ok(EXIT_OK);
    }
    writeln!(io.out, "project {}", doc["project"].as_str().unwrap_or(""))?;
    for s in doc["scenes"].as_array().into_iter().flatten() {
        let id = s["scene"].as_str().unwrap_or("");
        if s["built"] == true {
            writeln!(
                io.out,
                "  {:<16} built{}  {}  ({} candidate(s))",
                id,
                if s["approved"] == true {
                    ", approved"
                } else {
                    ""
                },
                s["output"].as_str().unwrap_or(""),
                s["candidates"]
            )?;
        } else {
            writeln!(io.out, "  {id:<16} not built")?;
        }
    }
    for o in &orphans {
        writeln!(io.out, "  {o:<16} orphan (no longer in the manifest)")?;
    }
    writeln!(
        io.out,
        "jobs: {} queued, {} running, {} succeeded, {} failed, {} cancelled",
        jobs["queued"], jobs["running"], jobs["succeeded"], jobs["failed"], jobs["cancelled"]
    )?;
    for j in jobs["needs_attention"].as_array().into_iter().flatten() {
        writeln!(
            io.out,
            "  job {} ({}): {}{}{}",
            short(j["key"].as_str().unwrap_or("")),
            j["scene"].as_str().unwrap_or(""),
            j["state"].as_str().unwrap_or(""),
            if j["unclear"] == true {
                ", provider state unknown"
            } else {
                ""
            },
            j["error"]
                .as_str()
                .map(|e| format!(": {e}"))
                .unwrap_or_default()
        )?;
    }
    writeln!(io.out, "Run `imgen plan` to see what a build would change.")?;
    Ok(EXIT_OK)
}

#[cfg(all(test, feature = "cli"))]
mod tests {
    use super::*;
    use crate::backend::mock::MockBackend;
    use crate::backend::{BackendError, Locality};
    use crate::build::quality::testutil::png;
    use crate::models::testutil::TempDir;
    use crate::project::cmd::{run as validate, ValidateArgs};

    const MODEL: &str = "fixture/with-references";

    fn catalog() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/models/catalog.fixture.json")
    }

    fn fast() -> PollOptions {
        PollOptions {
            interval: Duration::from_millis(1),
            timeout: Duration::from_secs(5),
        }
    }

    /// A runtime whose backend answers every job with these images (the last one repeats).
    fn runtime(configure: fn(&mut MockBackend)) -> Runtime<MockBackend> {
        Runtime {
            open: Box::new(move |_| {
                let mut b = MockBackend::instant();
                b.set_images(vec![png(1024, 576, 1), png(1024, 576, 2)]);
                configure(&mut b);
                Ok(b)
            }),
            poll: fast(),
            retry_delay: Duration::from_millis(1),
        }
    }

    fn common(dir: &Path, json: bool) -> CommonArgs {
        CommonArgs {
            path: dir.to_path_buf(),
            catalog: Some(catalog()),
            json,
            ..CommonArgs::default()
        }
    }

    /// Runs one command and returns its exit code, stdout and stderr.
    struct Run {
        code: u8,
        out: Vec<u8>,
        err: String,
    }

    impl Run {
        fn json(&self) -> serde_json::Value {
            serde_json::from_slice(&self.out)
                .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {:?}", self.out))
        }
    }

    macro_rules! run {
        ($f:expr) => {{
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = {
                let mut io = Io {
                    out: &mut out,
                    err: &mut err,
                };
                $f(&mut io)
            };
            Run {
                code,
                out,
                err: String::from_utf8(err).unwrap(),
            }
        }};
    }

    fn init_project() -> TempDir {
        let dir = TempDir::new();
        let args = InitArgs {
            dir: dir.path().to_path_buf(),
            model: MODEL.into(),
        };
        assert_eq!(
            init(
                &args,
                &mut Io {
                    out: &mut Vec::new(),
                    err: &mut Vec::new()
                }
            )
            .unwrap(),
            0
        );
        dir
    }

    async fn apply_json(dir: &Path, rt: &Runtime<MockBackend>) -> Run {
        let args = ApplyArgs {
            common: common(dir, true),
            force: vec![],
            dry_run: false,
            retry_unclear: false,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_apply(
            &args,
            rt,
            &mut Io {
                out: &mut out,
                err: &mut err,
            },
        )
        .await
        .unwrap();
        Run {
            code,
            out,
            err: String::from_utf8(err).unwrap(),
        }
    }

    #[tokio::test]
    async fn init_to_second_apply_builds_once_and_then_nothing() {
        let dir = init_project();
        let root = dir.path();

        // init: manifest, and .gitignore names .imgen/
        assert!(root.join("imgen.yaml").is_file());
        assert!(std::fs::read_to_string(root.join(".gitignore"))
            .unwrap()
            .lines()
            .any(|l| l == ".imgen/"));

        // validate accepts what init wrote
        validate(&ValidateArgs {
            path: root.to_path_buf(),
            catalog: Some(catalog()),
            json: false,
        })
        .unwrap();

        // plan: two scenes to create, JSON only on stdout, no file written
        let rt = runtime(|_| {});
        let r = run!(|io: &mut Io| run_plan(
            &PlanArgs {
                common: common(root, true),
                force: vec![]
            },
            &rt,
            io
        )
        .unwrap());
        assert_eq!(r.code, 0);
        let plan = r.json();
        assert_eq!(plan["jobs_total"], 2);
        assert_eq!(plan["entries"][0]["status"], "create");
        assert!(r.err.is_empty(), "plan logs nothing: {:?}", r.err);
        assert!(!root.join("imgen.lock").exists() && !root.join("output").exists());

        // first apply: two requests, images and lockfile written
        let first = apply_json(root, &rt).await;
        assert_eq!(first.code, 0, "{}", first.err);
        let doc = first.json();
        assert_eq!(doc["submitted"], 2);
        assert_eq!(doc["scenes"][0]["outcome"], "built");
        assert!(
            first.err.contains("wrote output/harbor.png"),
            "{}",
            first.err
        );
        assert!(root.join("output/harbor.png").is_file());
        assert!(root.join("output/lighthouse.png").is_file());
        assert!(root.join("imgen.lock").is_file());

        // second apply: zero jobs, zero requests
        let second = apply_json(root, &rt).await;
        assert_eq!(second.code, 0);
        let doc = second.json();
        assert_eq!(doc["jobs_planned"], 0);
        assert_eq!(doc["submitted"], 0);
        assert!(doc["scenes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "unchanged" && s["outcome"] == "skipped"));

        // status sees both scenes built
        let r = run!(|io: &mut Io| run_status(
            &StatusArgs {
                path: root.to_path_buf(),
                json: true
            },
            io
        )
        .unwrap());
        let st = r.json();
        assert_eq!(st["scenes"][0]["built"], true);
        assert_eq!(st["scenes"][1]["built"], true);
        assert_eq!(st["jobs"]["succeeded"], 2);
        assert_eq!(st["jobs"]["needs_attention"].as_array().unwrap().len(), 0);

        // generate rebuilds exactly one scene when forced
        let gen = GenerateArgs {
            scene: "harbor".into(),
            common: common(root, true),
            force: true,
            dry_run: false,
            retry_unclear: false,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_generate(
            &gen,
            &rt,
            &mut Io {
                out: &mut out,
                err: &mut err,
            },
        )
        .await
        .unwrap();
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let doc: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["submitted"], 1);
        let lighthouse = doc["scenes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["scene"] == "lighthouse")
            .unwrap();
        assert_eq!(lighthouse["outcome"], "skipped");
    }

    #[tokio::test]
    async fn dry_run_and_unknown_scene_touch_nothing() {
        let dir = init_project();
        let rt = runtime(|_| {});
        let args = ApplyArgs {
            common: common(dir.path(), true),
            force: vec![],
            dry_run: true,
            retry_unclear: false,
        };
        let r = {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run_apply(
                &args,
                &rt,
                &mut Io {
                    out: &mut out,
                    err: &mut err,
                },
            )
            .await
            .unwrap();
            Run {
                code,
                out,
                err: String::from_utf8(err).unwrap(),
            }
        };
        assert_eq!(r.code, 0);
        assert_eq!(r.json()["dry_run"], true);
        assert!(!dir.path().join(".imgen").exists());
        assert!(!dir.path().join("output").exists());

        let gen = GenerateArgs {
            scene: "nope".into(),
            common: common(dir.path(), false),
            force: false,
            dry_run: false,
            retry_unclear: false,
        };
        let e = run_generate(
            &gen,
            &rt,
            &mut Io {
                out: &mut Vec::new(),
                err: &mut Vec::new(),
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("unknown scene") && e.contains("harbor"), "{e}");
    }

    #[tokio::test]
    async fn exit_codes_tell_blocked_from_failed() {
        // A cloud backend without consent: scenes are blocked, nothing is sent -> 3.
        let dir = init_project();
        let cloud = runtime(|b| b.set_locality(Locality::Cloud));
        let r = apply_json(dir.path(), &cloud).await;
        assert_eq!(r.code, EXIT_INCOMPLETE, "{}", r.err);
        assert_eq!(r.json()["submitted"], 0);
        assert_eq!(r.json()["scenes"][0]["status"], "blocked");

        // A permanent provider error fails the job -> 1.
        let dir = init_project();
        let failing = runtime(|b| {
            b.fail_next_submit(BackendError::Api {
                provider: "Mock",
                status: 400,
                message: "bad input".into(),
            })
        });
        let r = apply_json(dir.path(), &failing).await;
        assert_eq!(r.code, EXIT_FAILED, "{}", r.err);
        assert_eq!(r.json()["scenes"][0]["outcome"], "failed");
        // The other scene was still built, and nothing wrote a token.
        assert_eq!(r.json()["scenes"][1]["outcome"], "built");
    }

    #[test]
    fn init_refuses_to_overwrite_and_keeps_an_existing_gitignore() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join(".gitignore"), "target/").unwrap();
        let args = InitArgs {
            dir: dir.path().to_path_buf(),
            model: DEFAULT_MODEL.into(),
        };
        let r = run!(|io: &mut Io| init(&args, io).unwrap());
        assert_eq!(r.code, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
            "target/\n.imgen/\n"
        );
        // the default model gets a catalog entry that loads and a manifest that validates
        let cat = dir.path().join(CATALOG_NAME);
        assert!(Catalog::load(&cat).is_ok());
        validate(&ValidateArgs {
            path: dir.path().to_path_buf(),
            catalog: Some(cat),
            json: false,
        })
        .unwrap();

        let again = init(
            &args,
            &mut Io {
                out: &mut Vec::new(),
                err: &mut Vec::new(),
            },
        );
        assert!(again.unwrap_err().to_string().contains("already exists"));
        // no duplicate line when init runs where the line is present
        assert!(!ensure_ignored(dir.path()).unwrap());
    }

    #[tokio::test]
    async fn review_commands_record_decisions_and_never_generate() {
        use crate::project::review_cmd::{
            run_approve, run_reject, run_review, run_select, ApproveArgs, RejectArgs, ReviewArgs,
            SelectArgs,
        };
        let dir = init_project();
        let root = dir.path();
        let manifest = std::fs::read_to_string(root.join("imgen.yaml")).unwrap();
        std::fs::write(
            root.join("imgen.yaml"),
            manifest.replace("variants: 1", "variants: 2"),
        )
        .unwrap();
        let rt = runtime(|_| {});
        assert_eq!(apply_json(root, &rt).await.code, 0);
        let state_before = std::fs::read(root.join(".imgen/state.json")).unwrap();

        let review = |scene: Option<&str>| {
            run!(|io: &mut Io| run_review(
                &ReviewArgs {
                    common: common(root, true),
                    scene: scene.map(str::to_string),
                    weights: vec![],
                },
                &rt,
                io
            )
            .unwrap())
        };
        let r = review(Some("harbor"));
        assert_eq!(r.code, 0);
        let doc = r.json();
        let cands = doc["scenes"][0]["candidates"].as_array().unwrap().clone();
        assert_eq!(cands.len(), 2);
        assert!(doc["scenes"][0]["manual"].is_null());
        assert!(
            doc["scenes"][0]["suggestion"].is_null(),
            "nothing assessed, nothing suggested"
        );
        assert!(doc["advisory"].as_str().unwrap().contains("never approve"));
        let (a, b) = (
            cands[0]["sha256"].as_str().unwrap().to_string(),
            cands[1]["sha256"].as_str().unwrap().to_string(),
        );

        // select + approve the second candidate, note kept.
        let r = run!(|io: &mut Io| run_select(
            &SelectArgs {
                scene: "harbor".into(),
                candidate: b[..12].into(),
                common: common(root, false),
                approve: true,
                note: Some("calmer light".into()),
            },
            &rt,
            io
        )
        .unwrap());
        assert_eq!(r.code, 0, "{}", r.err);
        let doc = review(Some("harbor")).json();
        assert_eq!(doc["scenes"][0]["manual"], b.as_str());
        assert_eq!(doc["scenes"][0]["choice_source"], "manual");

        // reject the other one with a note, then take the approval back.
        let r = run!(|io: &mut Io| run_reject(
            &RejectArgs {
                scene: "harbor".into(),
                candidate: a[..12].into(),
                common: common(root, false),
                note: Some("boats missing".into()),
            },
            &rt,
            io
        )
        .unwrap());
        assert_eq!(r.code, 0, "{}", r.err);
        let r = run!(|io: &mut Io| run_approve(
            &ApproveArgs {
                scene: "harbor".into(),
                common: common(root, false),
                release: true,
                note: None,
            },
            &rt,
            io
        )
        .unwrap());
        assert_eq!(r.code, 0, "{}", r.err);
        let doc = review(None).json();
        let harbor = &doc["scenes"][0];
        let rejected = harbor["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["sha256"] == a.as_str())
            .unwrap();
        assert_eq!(rejected["rejected"], true);
        assert_eq!(rejected["note"], "boats missing");
        assert_eq!(harbor["choice"], b.as_str());
        let lock = std::fs::read_to_string(root.join("imgen.lock")).unwrap();
        assert!(lock.contains("\"approved\": false"), "{lock}");

        // Unknown scene or candidate: an error, nothing changed.
        let err = run_select(
            &SelectArgs {
                scene: "harbor".into(),
                candidate: "zzzz".into(),
                common: common(root, false),
                approve: false,
                note: None,
            },
            &rt,
            &mut Io {
                out: &mut Vec::new(),
                err: &mut Vec::new(),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("no candidate"), "{err}");

        // None of this generated anything: same candidates and jobs as after the build.
        let before: serde_json::Value = serde_json::from_slice(&state_before).unwrap();
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join(".imgen/state.json")).unwrap())
                .unwrap();
        assert_eq!(before["candidates"], after["candidates"]);
        assert_eq!(before["jobs"], after["jobs"]);
    }
}
