//! Apply and job queue (BLD-003, JOB-001, QLT-001, BLD-004).
//!
//! Apply re-plans, refuses a plan that no longer matches the project, and then runs exactly the
//! planned jobs through the backend. Every job is a persisted record (`queued`, `running`,
//! `succeeded`, `failed`, `cancelled`) that is written before the request leaves the machine
//! and updated with the provider job id as soon as there is one, so a restart continues
//! instead of starting over. An external job whose state is unknown is never submitted again
//! unless the caller says so. Outputs are validated before they enter the cache; defective
//! ones go to quarantine. The image of a scene is written atomically and the lockfile last.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::cache::materialize;
use super::fingerprint::sha256_hex;
use super::plan::{build_plan, Plan, PlanEntry, PlanOptions, PlannedJob, Prep, Prepared, Status};
use super::quality::{validate_image, MAX_OUTPUT_BYTES};
use super::state::{CandidateRecord, HistoryKind, JobRecord, JobState};
use super::{blob_rel, quarantine_rel, BackendInfo, BuildError, Workspace};
use crate::backend::{
    validate_request, BackendError, ImageBackend, JobHandle, JobStatus, Locality, PollOptions,
};
use crate::fsguard;
use crate::models::catalog::Catalog;
use crate::project::Project;
use crate::security::{redact, CloudConsent};

/// Receives each progress line of a run as it happens (already redacted).
pub type ProgressFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct ApplyOptions {
    pub consent: CloudConsent,
    pub poll: PollOptions,
    /// Attempts per job (submit counts as an attempt).
    pub max_attempts: u32,
    pub retry_delay: Duration,
    /// Submit an external job again although its state is unknown (may be charged twice).
    pub allow_unclear_retry: bool,
    /// Set the flag to stop after the current poll; the job is marked cancelled.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Called with every event while the run is going; the report holds them all afterwards.
    pub progress: Option<ProgressFn>,
    /// Build only this scene (the plan is still checked as a whole).
    pub only: Option<String>,
    /// How the plan was made (estimates, budget, routing); apply plans again with the same
    /// options, so the fingerprints agree.
    pub plan: PlanOptions,
}

impl ApplyOptions {
    pub fn new(consent: CloudConsent, poll: PollOptions) -> Self {
        Self {
            consent,
            poll,
            max_attempts: 3,
            retry_delay: Duration::from_secs(2),
            allow_unclear_retry: false,
            cancel: None,
            progress: None,
            only: None,
            plan: PlanOptions::default(),
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::SeqCst))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SceneOutcome {
    /// Nothing to do (unchanged, blocked, orphan).
    Skipped,
    /// The image was written to the project.
    Built {
        output: String,
    },
    /// Candidates were added; the selected image is unchanged.
    Candidates,
    /// An approved image stays; new candidates wait for `select_candidate`.
    KeptApproved,
    /// A job is still running at the provider; the next apply resumes it.
    Pending(String),
    /// The provider state is unknown; the job was not submitted again.
    Unresolved(String),
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneReport {
    pub scene: String,
    pub outcome: SceneOutcome,
}

#[derive(Debug, Default)]
pub struct ApplyReport {
    pub scenes: Vec<SceneReport>,
    /// Requests sent to the backend in this run.
    pub submitted: u32,
    /// Progress and decisions, redacted; for the caller to print or log.
    pub events: Vec<String>,
}

impl ApplyReport {
    pub fn outcome(&self, scene: &str) -> Option<&SceneOutcome> {
        self.scenes
            .iter()
            .find(|s| s.scene == scene)
            .map(|s| &s.outcome)
    }
}

enum Stop {
    Pending(String),
    Unresolved(String),
    Failed(String),
    Cancelled,
}

enum JobEnd {
    Done,
    Stop(Stop),
}

struct Ctx<'a> {
    opts: &'a ApplyOptions,
    info: &'a BackendInfo,
    events: Vec<String>,
    submitted: u32,
}

impl Ctx<'_> {
    fn event(&mut self, msg: impl AsRef<str>) {
        let line = redact(msg.as_ref());
        if let Some(progress) = &self.opts.progress {
            progress(&line);
        }
        self.events.push(line);
    }
}

/// Plan again and run it. The plan given must match the project as it is now.
pub async fn apply<B: ImageBackend>(
    ws: &mut Workspace,
    project: &Project,
    catalog: &Catalog,
    backend: &B,
    plan: &Plan,
    opts: &ApplyOptions,
) -> Result<ApplyReport, BuildError> {
    let info = BackendInfo::of(backend);
    let popts = PlanOptions {
        consent: Some(opts.consent),
        force: plan.forced.iter().cloned().collect(),
        ..opts.plan.clone()
    };
    let (fresh, preps) = build_plan(ws, project, catalog, &info, &popts);
    if fresh.fingerprint != plan.fingerprint {
        return Err(BuildError::StalePlan {
            planned: plan.fingerprint.clone(),
            current: fresh.fingerprint,
        });
    }
    let mut ctx = Ctx {
        opts,
        info: &info,
        events: Vec::new(),
        submitted: 0,
    };
    supersede(ws, &fresh, &mut ctx)?;

    let ready: HashMap<&str, &Prepared> = preps
        .iter()
        .filter_map(|p| match p {
            Prep::Ready(p) => Some((p.scene.id.as_str(), p.as_ref())),
            Prep::Blocked { .. } => None,
        })
        .collect();
    let forced: BTreeSet<&str> = plan.forced.iter().map(String::as_str).collect();

    let mut scenes = Vec::new();
    for entry in &fresh.entries {
        let outcome = match ready.get(entry.scene.as_str()) {
            Some(p)
                if matches!(
                    entry.status,
                    Status::Create | Status::Update | Status::Missing
                ) && opts.only.as_deref().is_none_or(|o| o == entry.scene) =>
            {
                run_scene(
                    ws,
                    backend,
                    p,
                    entry,
                    forced.contains(entry.scene.as_str()),
                    &mut ctx,
                )
                .await?
            }
            _ => SceneOutcome::Skipped,
        };
        let stop = outcome == SceneOutcome::Cancelled;
        scenes.push(SceneReport {
            scene: entry.scene.clone(),
            outcome,
        });
        if stop {
            break;
        }
    }
    Ok(ApplyReport {
        scenes,
        submitted: ctx.submitted,
        events: ctx.events,
    })
}

/// Continue unfinished jobs after a restart: plan without changes and apply.
pub async fn resume<B: ImageBackend>(
    ws: &mut Workspace,
    project: &Project,
    catalog: &Catalog,
    backend: &B,
    opts: &ApplyOptions,
) -> Result<ApplyReport, BuildError> {
    let info = BackendInfo::of(backend);
    let popts = PlanOptions {
        consent: Some(opts.consent),
        force: Default::default(),
        ..opts.plan.clone()
    };
    let (plan, _) = build_plan(ws, project, catalog, &info, &popts);
    apply(ws, project, catalog, backend, &plan, opts).await
}

/// Unfinished jobs the current plan does not need any more (inputs changed) are cancelled.
fn supersede(ws: &mut Workspace, plan: &Plan, ctx: &mut Ctx) -> Result<(), BuildError> {
    let needed: BTreeSet<&str> = plan
        .entries
        .iter()
        .flat_map(|e| e.jobs.iter().map(|j| j.key.as_str()))
        .collect();
    let stale: Vec<(String, String)> = ws
        .open_jobs()
        .iter()
        .filter(|j| !needed.contains(j.key.as_str()))
        .map(|j| (j.key.clone(), j.scene.clone()))
        .collect();
    for (key, scene) in stale {
        ws.commit(|s| {
            if let Some(j) = s.job_mut(&key) {
                j.state = JobState::Cancelled;
            }
            s.log(
                HistoryKind::Superseded,
                &scene,
                None,
                None,
                format!("job {} is no longer needed", &key[..12]),
            );
        })?;
        ctx.event(format!("job {} superseded by changed inputs", &key[..12]));
    }
    Ok(())
}

async fn run_scene<B: ImageBackend>(
    ws: &mut Workspace,
    backend: &B,
    p: &Prepared,
    entry: &PlanEntry,
    forced: bool,
    ctx: &mut Ctx<'_>,
) -> Result<SceneOutcome, BuildError> {
    for job in &entry.jobs {
        match run_candidate(ws, backend, p, job, forced, ctx).await? {
            JobEnd::Done => {}
            JobEnd::Stop(Stop::Pending(m)) => return Ok(SceneOutcome::Pending(m)),
            JobEnd::Stop(Stop::Unresolved(m)) => return Ok(SceneOutcome::Unresolved(m)),
            JobEnd::Stop(Stop::Failed(m)) => return Ok(SceneOutcome::Failed(m)),
            JobEnd::Stop(Stop::Cancelled) => return Ok(SceneOutcome::Cancelled),
        }
    }
    if entry.keep_approved {
        ctx.event(format!(
            "scene {}: approved image kept; new candidates wait for a selection",
            p.scene.id
        ));
        return Ok(SceneOutcome::KeptApproved);
    }
    if !entry.materialize {
        return Ok(if entry.jobs.is_empty() {
            SceneOutcome::Skipped
        } else {
            SceneOutcome::Candidates
        });
    }
    let lock = ws.lock.scenes.get(&p.scene.id).cloned();
    let st = ws.state();
    let present =
        |c: &&CandidateRecord| fsguard::resolve_file(&ws.root, &c.blob, c.check.bytes).is_ok();
    // A restore picks the image the lockfile names; otherwise the first candidate.
    let restore = lock
        .as_ref()
        .filter(|l| entry.status == Status::Missing && l.fingerprint == p.fingerprint)
        .and_then(|l| {
            st.candidates
                .iter()
                .filter(|c| {
                    c.fingerprint == p.fingerprint && c.check.sha256 == l.output.check.sha256
                })
                .filter(present)
                .max_by_key(|c| c.take)
        });
    let chosen = restore
        .or_else(|| (0..p.variants).find_map(|i| st.candidate(&p.fingerprint, i).filter(present)));
    let Some(chosen) = chosen.cloned() else {
        return Ok(SceneOutcome::Failed(
            "no usable candidate in the cache".into(),
        ));
    };
    let approved = restore.is_some() && lock.as_ref().is_some_and(|l| l.approved);
    let (kind, detail) = if forced {
        (
            HistoryKind::Forced,
            "forced regeneration, new candidate selected",
        )
    } else {
        (HistoryKind::Built, "built from candidate")
    };
    materialize(
        ws,
        p,
        &chosen,
        approved,
        kind,
        format!("{detail} {} (take {})", chosen.index, chosen.take),
    )?;
    ctx.event(format!("scene {}: wrote {}", p.scene.id, p.output_path));
    Ok(SceneOutcome::Built {
        output: p.output_path.clone(),
    })
}

fn set_job(
    ws: &mut Workspace,
    key: &str,
    f: impl FnOnce(&mut JobRecord),
) -> Result<(), BuildError> {
    ws.commit(|s| {
        if let Some(j) = s.job_mut(key) {
            f(j)
        }
    })
}

fn is_ambiguous(e: &BackendError) -> bool {
    match e {
        BackendError::Transport(_)
        | BackendError::Timeout { .. }
        | BackendError::InvalidResponse(_) => true,
        BackendError::Api { status, .. } => *status >= 500,
        _ => false,
    }
}

fn is_permanent(e: &BackendError) -> bool {
    match e {
        BackendError::UnsupportedFeature { .. }
        | BackendError::ModelUnavailable(_)
        | BackendError::ResourceLimit(_)
        | BackendError::EgressDenied(_) => true,
        BackendError::Api { status, .. } => (400..500).contains(status) && *status != 429,
        _ => false,
    }
}

async fn run_candidate<B: ImageBackend>(
    ws: &mut Workspace,
    backend: &B,
    p: &Prepared,
    job: &PlannedJob,
    forced: bool,
    ctx: &mut Ctx<'_>,
) -> Result<JobEnd, BuildError> {
    let key = job.key.as_str();
    let short = &key[..12];
    if ws.state().job(key).is_none() {
        let rec = JobRecord {
            key: key.to_string(),
            fingerprint: p.fingerprint.clone(),
            index: job.index,
            take: job.take,
            scene: p.scene.id.clone(),
            state: JobState::Queued,
            attempts: 0,
            submit_started: false,
            provider_job_id: None,
            poll_hint: None,
            output_url: None,
            unclear: false,
            error: None,
        };
        ws.commit(|s| s.jobs.push(rec))?;
    }
    loop {
        if ctx.opts.cancelled() {
            return cancel_job(ws, key, &p.scene.id, ctx);
        }
        let rec = ws.state().job(key).cloned().expect("job record exists");
        match rec.state {
            JobState::Succeeded => {
                if ws.state().candidates.iter().any(|c| c.key == key) {
                    return Ok(JobEnd::Done);
                }
                set_job(ws, key, |j| j.state = JobState::Queued)?;
            }
            JobState::Cancelled => return Ok(JobEnd::Stop(Stop::Cancelled)),
            JobState::Failed => {
                if rec.unclear {
                    if ctx.info.locality == Locality::Cloud && !ctx.opts.allow_unclear_retry {
                        return Ok(JobEnd::Stop(Stop::Unresolved(format!(
                            "job {short}: the provider state is unknown; not submitted again \
                             (it may already be running or charged)"
                        ))));
                    }
                    ctx.event(format!(
                        "job {short}: unclear state, submitting again as allowed"
                    ));
                } else if rec.attempts >= ctx.opts.max_attempts {
                    return Ok(JobEnd::Stop(Stop::Failed(format!(
                        "job {short}: retries exhausted after {} attempt(s): {}",
                        rec.attempts,
                        rec.error.unwrap_or_default()
                    ))));
                } else {
                    tokio::time::sleep(ctx.opts.retry_delay).await;
                }
                set_job(ws, key, |j| {
                    j.state = JobState::Queued;
                    j.unclear = false;
                })?;
            }
            JobState::Queued => {
                if let Some(stop) = submit(ws, backend, p, key, ctx).await? {
                    return Ok(JobEnd::Stop(stop));
                }
            }
            JobState::Running => {
                if rec.output_url.is_some() {
                    match fetch(ws, backend, p, &rec, forced, ctx).await? {
                        Some(end) => return Ok(end),
                        None => continue,
                    }
                } else if rec.provider_job_id.is_some() {
                    ctx.event(format!("job {short}: resuming at the provider"));
                    if let Some(stop) = poll(ws, backend, &rec, ctx).await? {
                        return Ok(JobEnd::Stop(stop));
                    }
                } else if ctx.info.locality == Locality::Cloud && !ctx.opts.allow_unclear_retry {
                    set_job(ws, key, |j| {
                        j.state = JobState::Failed;
                        j.unclear = true;
                        j.error = Some("interrupted while submitting; provider job unknown".into());
                    })?;
                } else {
                    set_job(ws, key, |j| j.state = JobState::Queued)?;
                }
            }
        }
    }
}

fn cancel_job(
    ws: &mut Workspace,
    key: &str,
    scene: &str,
    ctx: &mut Ctx,
) -> Result<JobEnd, BuildError> {
    ws.commit(|s| {
        if let Some(j) = s.job_mut(key) {
            j.state = JobState::Cancelled;
        }
        s.log(
            HistoryKind::Cancelled,
            scene,
            None,
            None,
            format!("job {}", &key[..12]),
        );
    })?;
    ctx.event(format!("job {} cancelled", &key[..12]));
    Ok(JobEnd::Stop(Stop::Cancelled))
}

/// Record a failed attempt. A new attempt starts a new provider job, so the old ids go.
fn fail(
    ws: &mut Workspace,
    key: &str,
    message: &str,
    unclear: bool,
    permanent_at: Option<u32>,
) -> Result<(), BuildError> {
    let message = redact(message);
    set_job(ws, key, |j| {
        j.state = JobState::Failed;
        j.error = Some(message);
        j.unclear = unclear;
        j.provider_job_id = None;
        j.poll_hint = None;
        j.output_url = None;
        if let Some(max) = permanent_at {
            j.attempts = j.attempts.max(max);
        }
    })
}

/// Queued -> running: persist the intent, send the request, persist the provider job id.
async fn submit<B: ImageBackend>(
    ws: &mut Workspace,
    backend: &B,
    p: &Prepared,
    key: &str,
    ctx: &mut Ctx<'_>,
) -> Result<Option<Stop>, BuildError> {
    let short = &key[..12];
    let max = ctx.opts.max_attempts;
    if let Err(e) = validate_request(backend.name(), &p.request, &p.capabilities) {
        fail(ws, key, &e.to_string(), false, Some(max))?;
        return Ok(Some(Stop::Failed(redact(&e.to_string()))));
    }
    set_job(ws, key, |j| {
        j.state = JobState::Running;
        j.attempts += 1;
        j.submit_started = true;
        j.error = None;
    })?;
    match backend.submit(&p.request).await {
        Ok(handle) => {
            ctx.submitted += 1;
            ctx.event(format!("job {short}: submitted as {}", handle.id));
            let done = match &handle.status {
                JobStatus::Succeeded { output_url } => Some(output_url.clone()),
                _ => None,
            };
            set_job(ws, key, |j| {
                j.provider_job_id = Some(handle.id.clone());
                j.poll_hint = handle.poll_hint.clone();
                j.output_url = done;
            })?;
            Ok(None)
        }
        Err(e) => {
            let msg = e.to_string();
            if is_permanent(&e) {
                fail(ws, key, &msg, false, Some(max))?;
                Ok(Some(Stop::Failed(redact(&msg))))
            } else if is_ambiguous(&e) {
                let cloud = ctx.info.locality == Locality::Cloud;
                fail(ws, key, &msg, cloud, None)?;
                if cloud && !ctx.opts.allow_unclear_retry {
                    Ok(Some(Stop::Unresolved(format!(
                        "job {short}: the request may have reached the provider ({}); not repeated",
                        redact(&msg)
                    ))))
                } else {
                    Ok(None)
                }
            } else {
                // Rate limited: the provider did not accept the job; a bounded retry is safe.
                fail(ws, key, &msg, false, None)?;
                Ok(None)
            }
        }
    }
}

/// Poll a job that has a provider id until it finishes, times out or is cancelled.
async fn poll<B: ImageBackend>(
    ws: &mut Workspace,
    backend: &B,
    rec: &JobRecord,
    ctx: &mut Ctx<'_>,
) -> Result<Option<Stop>, BuildError> {
    let key = rec.key.as_str();
    let short = &key[..12];
    let handle = JobHandle {
        id: rec.provider_job_id.clone().unwrap_or_default(),
        status: JobStatus::Running,
        poll_hint: rec.poll_hint.clone(),
    };
    let start = Instant::now();
    loop {
        if ctx.opts.cancelled() {
            return match cancel_job(ws, key, &rec.scene, ctx)? {
                JobEnd::Stop(s) => Ok(Some(s)),
                JobEnd::Done => Ok(None),
            };
        }
        if start.elapsed() > ctx.opts.poll.timeout {
            return Ok(Some(Stop::Pending(format!(
                "job {short}: still running at the provider after {} s; the next apply resumes it",
                ctx.opts.poll.timeout.as_secs()
            ))));
        }
        tokio::time::sleep(ctx.opts.poll.interval).await;
        match backend.status(&handle).await {
            Ok(JobStatus::Succeeded { output_url }) => {
                set_job(ws, key, |j| {
                    j.output_url = Some(output_url);
                    j.unclear = false;
                })?;
                return Ok(None);
            }
            Ok(JobStatus::Failed { message }) => {
                fail(ws, key, &message, false, None)?;
                return Ok(None);
            }
            Ok(JobStatus::Cancelled { message }) => {
                let max = ctx.opts.max_attempts;
                fail(ws, key, &message, false, Some(max))?;
                return Ok(Some(Stop::Failed(format!(
                    "job {short} was cancelled by the provider: {}",
                    redact(&message)
                ))));
            }
            Ok(JobStatus::Queued | JobStatus::Running) => {}
            Err(e) => {
                let msg = redact(&e.to_string());
                set_job(ws, key, |j| {
                    j.unclear = true;
                    j.error = Some(msg.clone());
                })?;
                return Ok(Some(Stop::Pending(format!(
                    "job {short}: the provider state is unknown ({msg}); the job stays running \
                     and is not submitted again"
                ))));
            }
        }
    }
}

/// Fetch, validate and store the output. `None` means: look at the job again (it failed an
/// attempt and may be retried).
async fn fetch<B: ImageBackend>(
    ws: &mut Workspace,
    backend: &B,
    p: &Prepared,
    rec: &JobRecord,
    forced: bool,
    ctx: &mut Ctx<'_>,
) -> Result<Option<JobEnd>, BuildError> {
    let key = rec.key.as_str();
    let short = &key[..12];
    let url = rec.output_url.clone().unwrap_or_default();
    let bytes = match backend.fetch_output(&url).await {
        Ok(b) => b,
        Err(e) => {
            let msg = redact(&e.to_string());
            set_job(ws, key, |j| j.error = Some(msg.clone()))?;
            return Ok(Some(JobEnd::Stop(Stop::Pending(format!(
                "job {short}: the output could not be fetched ({msg}); the next apply retries the download"
            )))));
        }
    };
    let report = match validate_image(&bytes, &p.expectation) {
        Ok(r) => r,
        Err(qe) => {
            let sha = sha256_hex(&bytes);
            let rel = quarantine_rel(&sha);
            let msg = format!("output rejected: {qe}");
            ws.commit(|s| {
                s.artifacts.insert(rel.clone());
                s.log(
                    HistoryKind::Quarantined,
                    &p.scene.id,
                    Some(&sha),
                    None,
                    msg.clone(),
                );
            })?;
            if !bytes.is_empty() && bytes.len() as u64 <= MAX_OUTPUT_BYTES {
                let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
                fsguard::ensure_dir(&ws.root, dir).map_err(|e| BuildError::Io(e.to_string()))?;
                fsguard::write_atomic(&ws.root.join(&rel), &bytes)
                    .map_err(|e| BuildError::Io(e.kind().to_string()))?;
            }
            fail(ws, key, &msg, false, None)?;
            ctx.event(format!("job {short}: {msg}; kept in quarantine as {rel}"));
            return Ok(None);
        }
    };
    let blob = blob_rel(&report.sha256, &report.format);
    ws.commit(|s| {
        s.artifacts.insert(blob.clone());
    })?;
    let dir = blob.rsplit_once('/').map_or("", |(d, _)| d);
    fsguard::ensure_dir(&ws.root, dir).map_err(|e| BuildError::Io(e.to_string()))?;
    fsguard::write_atomic(&ws.root.join(&blob), &bytes)
        .map_err(|e| BuildError::Io(e.kind().to_string()))?;
    let cand = CandidateRecord {
        key: key.to_string(),
        fingerprint: p.fingerprint.clone(),
        index: rec.index,
        take: rec.take,
        forced: forced && rec.take > 0,
        blob,
        check: report.clone(),
    };
    let scene = p.scene.id.clone();
    let kind = if cand.forced {
        HistoryKind::Forced
    } else {
        HistoryKind::Generated
    };
    ws.commit(|s| {
        s.candidates.push(cand);
        if let Some(j) = s.job_mut(key) {
            j.state = JobState::Succeeded;
            j.error = None;
            j.unclear = false;
        }
        s.log(
            kind,
            &scene,
            Some(&report.sha256),
            None,
            format!(
                "candidate {} take {} passed the technical check",
                rec.index, rec.take
            ),
        );
    })?;
    ctx.event(format!("job {short}: candidate {} stored", rec.index));
    Ok(Some(JobEnd::Done))
}
