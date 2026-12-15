//! Plan without side effects (BLD-002): classifies every scene as `create`, `update`,
//! `unchanged`, `missing`, `blocked` or `orphan`, with reasons, the jobs that would run and an
//! estimate where the numbers are known.
//!
//! Planning reads the manifest, the reference files, the lockfile and the state. It starts no
//! inference, writes nothing and deletes nothing; orphans are only reported.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;

use super::fingerprint::{
    candidate_key, canonical_json, sha256_hex, BackendInput, LockInputs, ModelInput, ParamsInput,
    ReferenceInput, RequestInput, StateInput,
};
use super::lock::LockEntry;
use super::quality::{Dimensions, Expectation, Kind, MAX_OUTPUT_BYTES};
use super::state::{JobState, State};
use super::{BackendInfo, Workspace};
use crate::backend::{Capabilities, GenerationRequest, Locality, OutputFormat};
use crate::estimate::Estimator;
use crate::fsguard::{self, PathError, MAX_REFERENCE_BYTES};
use crate::license::{check_scene, provenance};
use crate::models::catalog::Catalog;
use crate::project::compose::compose;
use crate::project::manifest::LocalityRule;
use crate::project::manifest::OutputFormat as ManifestFormat;
use crate::project::resolve::{resolve_scene_with, ResolvedScene};
use crate::project::Project;
use crate::route::{route, LocalLimits, RouteContext, RouteDecision};
use crate::security::{ensure_egress, CloudConsent};

const DEFAULT_WEBP_QUALITY: f32 = 80.0;
const DEFAULT_OUTPUT_DIR: &str = "output";

// ---------------------------------------------------------------------------
// Preparation: everything about a scene that the plan and apply share
// ---------------------------------------------------------------------------

/// A scene that can be built: resolved, composed, fingerprinted.
#[derive(Debug)]
pub struct Prepared {
    pub scene: ResolvedScene,
    pub inputs: LockInputs,
    pub fingerprint: String,
    pub request: GenerationRequest,
    pub capabilities: Capabilities,
    /// Project-relative path of the selected image.
    pub output_path: String,
    pub expectation: Expectation,
    pub provenance: serde_json::Value,
    pub variants: u32,
    /// Why the model was chosen, when the scene asked for `auto`.
    pub route: Option<RouteDecision>,
}

#[derive(Debug)]
pub enum Prep {
    Ready(Box<Prepared>),
    /// Cannot be built; the reasons come from the catalog, license check or composer.
    Blocked {
        scene: String,
        reasons: Vec<String>,
    },
}

fn effective_consent(project: &Project, consent: CloudConsent) -> CloudConsent {
    if consent == CloudConsent::None && project.manifest.backend.allow_cloud {
        CloudConsent::ProjectApproved
    } else {
        consent
    }
}

pub fn prepare_all(
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    consent: CloudConsent,
) -> Vec<Prep> {
    prepare_all_with(project, catalog, info, consent, &PlanOptions::default())
}

pub fn prepare_all_with(
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    consent: CloudConsent,
    opts: &PlanOptions,
) -> Vec<Prep> {
    (0..project.manifest.scenes.len())
        .map(|i| prepare_scene_with(project, catalog, info, consent, opts, i))
        .collect()
}

pub(crate) fn prepare_scene(
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    consent: CloudConsent,
    i: usize,
) -> Prep {
    prepare_scene_with(project, catalog, info, consent, &PlanOptions::default(), i)
}

pub(crate) fn prepare_scene_with(
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    consent: CloudConsent,
    opts: &PlanOptions,
    i: usize,
) -> Prep {
    let m = &project.manifest;
    let id = m.scenes[i].id.value.clone();
    let blocked = |reasons: Vec<String>| Prep::Blocked {
        scene: id.clone(),
        reasons,
    };
    let mut decision: Option<RouteDecision> = None;
    let resolved = resolve_scene_with(project, i, catalog, &mut |s| {
        let references = compose(project, s, usize::MAX, crate::route::AUTO)
            .map_err(|e| e.to_string())?
            .items
            .len();
        let ctx = RouteContext {
            backend: Some(info),
            local: opts.local.as_ref(),
            estimator: &opts.estimator,
        };
        let d = route(&ctx, m, catalog, s, references);
        let chosen = d.chosen.clone();
        let lines = d.blocked_reasons(&s.id);
        decision = Some(d);
        chosen.ok_or_else(|| lines.join("\n"))
    });
    let scene = match resolved {
        Ok(s) => s,
        Err(e) => {
            return match decision {
                Some(d) if d.chosen.is_none() => blocked(d.blocked_reasons(&id)),
                _ => blocked(vec![e.to_string()]),
            }
        }
    };
    let Ok(entry) = catalog.get(&scene.model) else {
        return blocked(vec![format!("unknown model {}", scene.model)]);
    };

    let mut reasons = Vec::new();
    if entry.backend != info.name {
        reasons.push(format!(
            "model {} belongs to backend {}, not {}",
            entry.id, entry.backend, info.name
        ));
    }
    let allowed = &m.backend.allowed;
    if !allowed.is_empty() && !allowed.contains(&info.name) {
        reasons.push(format!(
            "backend {} is not in the project's allowed backends ({})",
            info.name,
            allowed.join(", ")
        ));
    }
    if let Err(e) = ensure_egress(
        &info.name,
        info.locality,
        effective_consent(project, consent),
    ) {
        reasons.push(e.to_string());
    }
    if m.routing.locality == LocalityRule::LocalOnly && info.locality == Locality::Cloud {
        reasons.push(format!(
            "routing.locality is local_only, but backend {} sends data to an external service",
            info.name
        ));
    }
    for f in check_scene(m, &scene, entry).blocked() {
        reasons.push(format!("{}: {}", f.subject, f.detail));
    }

    let mut references = Vec::new();
    let mut composed = None;
    match compose(
        project,
        &scene,
        entry.capabilities.max_references,
        &entry.id,
    ) {
        Ok(c) => {
            for item in &c.items {
                let read = fsguard::resolve_file(&project.root, &item.path, MAX_REFERENCE_BYTES)
                    .and_then(|p| fsguard::read_limited(&p, MAX_REFERENCE_BYTES));
                match read {
                    Ok(bytes) => references.push(ReferenceInput {
                        index: item.index,
                        asset: item.asset_id.clone(),
                        role: serde_json::to_value(item.role)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default(),
                        variant: item.variant.clone(),
                        media_type: item.media_type.to_string(),
                        sha256: sha256_hex(&bytes),
                    }),
                    Err(e) => reasons.push(format!(
                        "reference {} of asset {}: {e}",
                        item.path, item.asset_id
                    )),
                }
            }
            composed = Some(c);
        }
        Err(e) => reasons.push(e.to_string()),
    }
    let Some(composed) = composed.filter(|_| reasons.is_empty()) else {
        return blocked(reasons);
    };

    let (dir, format, quality, kind) = match m.outputs.first() {
        Some(o) => match o.format {
            ManifestFormat::Png => (o.dir.value.clone(), OutputFormat::Png, None, Kind::Png),
            ManifestFormat::Webp => {
                let q = o.quality.unwrap_or(DEFAULT_WEBP_QUALITY);
                (
                    o.dir.value.clone(),
                    OutputFormat::Webp { quality: q },
                    Some(q.to_string()),
                    Kind::Webp,
                )
            }
        },
        None => (
            DEFAULT_OUTPUT_DIR.to_string(),
            OutputFormat::Png,
            None,
            Kind::Png,
        ),
    };
    let request = composed.to_request(&scene, &project.root, format);
    let inputs = LockInputs {
        model: ModelInput {
            id: entry.id.clone(),
            revision: entry.revision.clone(),
            backend: entry.backend.clone(),
            quantization: entry.quantization.clone(),
        },
        backend: BackendInput {
            name: info.name.clone(),
            version: info.version.clone(),
        },
        request: RequestInput {
            prompt: request.prompt.clone(),
            width: scene.width,
            height: scene.height,
            output_format: kind.ext().to_string(),
            quality,
        },
        params: ParamsInput {
            seed: scene.seed,
            steps: scene.steps,
        },
        references,
        states: composed
            .states
            .iter()
            .map(|s| StateInput {
                asset: s.asset_id.clone(),
                variant: s.variant.clone(),
                description: s.description.clone(),
            })
            .collect(),
    };
    let dimensions = match info.locality {
        Locality::Local if !info.may_adjust_size => Dimensions::Exact {
            width: scene.width,
            height: scene.height,
        },
        // An agreed downscale (or a provider choosing the size) keeps the aspect ratio only.
        Locality::Local | Locality::Cloud => Dimensions::Aspect {
            width: scene.width,
            height: scene.height,
        },
    };
    Prep::Ready(Box::new(Prepared {
        fingerprint: inputs.fingerprint(),
        output_path: format!("{dir}/{}.{}", scene.id, kind.ext()),
        provenance: serde_json::to_value(provenance(m, &scene, entry))
            .expect("provenance serializes"),
        capabilities: entry.to_capabilities(),
        expectation: Expectation {
            kind,
            dimensions,
            max_bytes: MAX_OUTPUT_BYTES,
        },
        variants: scene.variants,
        route: decision,
        inputs,
        request,
        scene,
    }))
}

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Create,
    Update,
    Unchanged,
    Missing,
    Blocked,
    Orphan,
}

/// Numbers are `None` when unknown; nothing is guessed.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct Estimate {
    pub seconds: Option<f64>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedJob {
    pub index: u32,
    pub take: u32,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanEntry {
    pub scene: String,
    pub status: Status,
    pub reasons: Vec<String>,
    pub fingerprint: Option<String>,
    pub output: Option<String>,
    pub jobs: Vec<PlannedJob>,
    /// The output is written (or restored) from a candidate when the jobs are done.
    pub materialize: bool,
    /// An approved image stays; new candidates wait for an explicit selection.
    pub keep_approved: bool,
    pub estimate: Estimate,
    /// Why the model was chosen, for scenes with `model: auto`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<RouteDecision>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub project: String,
    /// Hash over what apply would do; apply refuses a plan whose fingerprint no longer matches.
    pub fingerprint: String,
    /// Scenes whose candidates are regenerated regardless of the cache.
    pub forced: Vec<String>,
    pub entries: Vec<PlanEntry>,
    pub estimate: Estimate,
    /// Caveats about the estimate, e.g. that prices are examples.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Plan {
    pub fn jobs_total(&self) -> usize {
        self.entries.iter().map(|e| e.jobs.len()).sum()
    }

    pub fn count(&self, status: Status) -> usize {
        self.entries.iter().filter(|e| e.status == status).count()
    }

    pub fn entry(&self, scene: &str) -> Option<&PlanEntry> {
        self.entries.iter().find(|e| e.scene == scene)
    }
}

#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    pub consent: Option<CloudConsent>,
    pub force: BTreeSet<String>,
    /// Known run time of one job; overrides the benchmarks. `None` means look it up.
    pub seconds_per_job: Option<f64>,
    /// Known price of one job; overrides the price list. `None` means look it up (local
    /// backends cost nothing).
    pub cost_per_job_usd: Option<f64>,
    /// Measurements, prices and the spending limit (RTE-002).
    pub estimator: Estimator,
    /// What the local backend offers; routing and admission use it (RTE-001).
    pub local: Option<LocalLimits>,
}

enum OutState {
    Ok,
    Missing,
    Modified,
}

fn output_state(root: &Path, l: &LockEntry) -> OutState {
    match fsguard::resolve_file(root, &l.output.path, MAX_OUTPUT_BYTES) {
        Err(PathError::Missing) => OutState::Missing,
        Err(_) => OutState::Modified,
        Ok(p) => match fsguard::read_limited(&p, MAX_OUTPUT_BYTES) {
            Ok(b) if sha256_hex(&b) == l.output.check.sha256 => OutState::Ok,
            _ => OutState::Modified,
        },
    }
}

fn blob_present(root: &Path, c: &super::state::CandidateRecord) -> bool {
    fsguard::resolve_file(root, &c.blob, c.check.bytes).is_ok()
}

/// Candidates that must be generated: none for an index the cache or the lockfile already has,
/// unless regeneration is forced. A job that is still pending is picked up, not duplicated.
fn needed_jobs(
    ws: &Workspace,
    p: &Prepared,
    forced: bool,
    lock: Option<&LockEntry>,
) -> Vec<PlannedJob> {
    let st: &State = ws.state();
    let mut out = Vec::new();
    for index in 0..p.variants {
        let cached = st
            .candidate(&p.fingerprint, index)
            .is_some_and(|c| blob_present(&ws.root, c));
        let locked = lock.is_some_and(|l| {
            l.fingerprint == p.fingerprint && l.candidates.iter().any(|c| c.index == index)
        });
        if !forced && (cached || locked) {
            continue;
        }
        let newest_candidate = st
            .candidates
            .iter()
            .filter(|c| c.fingerprint == p.fingerprint && c.index == index)
            .map(|c| c.take)
            .max();
        let pending = st
            .jobs
            .iter()
            .filter(|j| {
                // A forced scene gets a new take instead of a job that failed for good; one whose
                // provider state is unknown is still picked up, so it is never sent twice.
                j.fingerprint == p.fingerprint
                    && j.index == index
                    && match j.state {
                        JobState::Queued | JobState::Running => true,
                        JobState::Failed => !forced || j.unclear,
                        _ => false,
                    }
                    && newest_candidate.is_none_or(|t| j.take > t)
            })
            .map(|j| j.take)
            .max();
        let take =
            pending.unwrap_or_else(|| st.latest_take(&p.fingerprint, index).map_or(0, |t| t + 1));
        out.push(PlannedJob {
            index,
            take,
            key: candidate_key(&p.fingerprint, index, take),
        });
    }
    out
}

/// Estimate for `n` jobs of `p` (or of an unknown scene when `p` is `None`). A value no source
/// knows stays `None`.
fn estimate(p: Option<&Prepared>, n: usize, info: &BackendInfo, o: &PlanOptions) -> Estimate {
    let jobs = n as f64;
    let seconds_each = o.seconds_per_job.or_else(|| {
        let p = p?;
        let key = match info.locality {
            Locality::Local => o.estimator.hardware.as_str(),
            Locality::Cloud => info.name.as_str(),
        };
        o.estimator.seconds_per_job(
            key,
            &p.inputs.model.id,
            p.inputs.model.quantization.as_deref(),
            p.scene.width,
            p.scene.height,
        )
    });
    let cost_each = o.cost_per_job_usd.or_else(|| match info.locality {
        Locality::Local => None,
        Locality::Cloud => p.and_then(|p| o.estimator.cost_per_job(&p.inputs.model.id)),
    });
    Estimate {
        seconds: seconds_each.map(|s| s * jobs),
        cost_usd: cost_each
            .map(|c| c * jobs)
            .or(if info.locality == Locality::Local || n == 0 {
                Some(0.0)
            } else {
                None
            }),
    }
}

fn sum(entries: &[PlanEntry], f: impl Fn(&Estimate) -> Option<f64>) -> Option<f64> {
    entries.iter().map(|e| f(&e.estimate)).sum::<Option<f64>>()
}

pub fn plan(
    ws: &Workspace,
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    opts: &PlanOptions,
) -> Plan {
    build_plan(ws, project, catalog, info, opts).0
}

/// The plan and the prepared scenes it was made from (apply needs both).
pub(crate) fn build_plan(
    ws: &Workspace,
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    opts: &PlanOptions,
) -> (Plan, Vec<Prep>) {
    let consent = opts.consent.unwrap_or(CloudConsent::None);
    let preps = prepare_all_with(project, catalog, info, consent, opts);
    let mut entries = Vec::new();
    for prep in &preps {
        let entry = match prep {
            Prep::Blocked { scene, reasons } => PlanEntry {
                scene: scene.clone(),
                status: Status::Blocked,
                reasons: reasons.clone(),
                fingerprint: None,
                output: None,
                jobs: vec![],
                materialize: false,
                keep_approved: false,
                estimate: estimate(None, 0, info, opts),
                route: None,
            },
            Prep::Ready(p) => plan_scene(ws, p, info, opts),
        };
        entries.push(entry);
    }
    let known: BTreeSet<&str> = project
        .manifest
        .scenes
        .iter()
        .map(|s| s.id.value.as_str())
        .collect();
    for (id, l) in &ws.lock.scenes {
        if !known.contains(id.as_str()) {
            entries.push(PlanEntry {
                scene: id.clone(),
                status: Status::Orphan,
                reasons: vec![format!(
                    "scene is no longer in the manifest; {} and its candidates are kept",
                    l.output.path
                )],
                fingerprint: Some(l.fingerprint.clone()),
                output: Some(l.output.path.clone()),
                jobs: vec![],
                materialize: false,
                keep_approved: false,
                estimate: estimate(None, 0, info, opts),
                route: None,
            });
        }
    }
    if let (Locality::Cloud, Some(limit)) = (info.locality, opts.estimator.max_cost_usd) {
        // Spending is checked scene by scene, in manifest order, before anything is sent.
        let mut spent = 0.0;
        for e in entries.iter_mut().filter(|e| !e.jobs.is_empty()) {
            let why = match e.estimate.cost_usd {
                Some(c) if spent + c <= limit + 1e-9 => {
                    spent += c;
                    None
                }
                Some(c) => Some(format!(
                    "estimated cost ${c:.2} would exceed the budget of ${limit:.2} \
                     (${spent:.2} already planned); nothing is sent"
                )),
                None => Some(format!(
                    "cost unknown (no price for this model), so it cannot be checked against \
                     the budget of ${limit:.2}; nothing is sent"
                )),
            };
            if let Some(why) = why {
                e.status = Status::Blocked;
                e.reasons.push(why);
                e.jobs.clear();
                e.materialize = false;
                e.keep_approved = false;
                e.estimate = estimate(None, 0, info, opts);
            }
        }
    }
    let forced: Vec<String> = opts.force.iter().cloned().collect();
    let digest = serde_json::json!({
        "project": project.manifest.project.id.value,
        "forced": forced,
        "scenes": entries.iter().map(|e| serde_json::json!({
            "scene": e.scene,
            "status": e.status,
            "fingerprint": e.fingerprint,
            "jobs": e.jobs.iter().map(|j| &j.key).collect::<Vec<_>>(),
            "materialize": e.materialize,
            "keep_approved": e.keep_approved,
        })).collect::<Vec<_>>(),
    });
    let total = Estimate {
        seconds: sum(&entries, |e| e.seconds),
        cost_usd: sum(&entries, |e| e.cost_usd),
    };
    (
        Plan {
            project: project.manifest.project.id.value.clone(),
            fingerprint: sha256_hex(canonical_json(&digest).as_bytes()),
            forced,
            entries,
            estimate: total,
            notes: if info.locality == Locality::Cloud {
                opts.estimator.price_note().into_iter().collect()
            } else {
                Vec::new()
            },
        },
        preps,
    )
}

fn plan_scene(ws: &Workspace, p: &Prepared, info: &BackendInfo, opts: &PlanOptions) -> PlanEntry {
    let id = p.scene.id.clone();
    let lock = ws.lock.scenes.get(&id);
    let forced = opts.force.contains(&id);
    let mut reasons: Vec<String> = Vec::new();
    let mut materialize = false;
    let mut keep_approved = false;
    let mut status;
    let mut jobs = needed_jobs(ws, p, forced, lock);

    let blocked = |status: &mut Status, reasons: &mut Vec<String>, why: String| {
        *status = Status::Blocked;
        reasons.push(why);
    };

    match lock {
        None => {
            status = Status::Create;
            materialize = true;
            reasons.push("no lock entry: the scene was never built".into());
            let target = ws.root.join(&p.output_path);
            if target.symlink_metadata().is_ok() && !ws.state().artifacts.contains(&p.output_path) {
                blocked(
                    &mut status,
                    &mut reasons,
                    format!(
                        "{} exists and was not created by imgen; it will not be overwritten",
                        p.output_path
                    ),
                );
            }
        }
        Some(l) => {
            let out = output_state(&ws.root, l);
            if l.fingerprint == p.fingerprint {
                match out {
                    OutState::Ok if !forced && jobs.is_empty() => {
                        status = Status::Unchanged;
                    }
                    OutState::Ok => {
                        status = Status::Update;
                        keep_approved = forced && l.approved;
                        materialize = forced && !l.approved;
                        reasons.push(if forced {
                            "forced regeneration".into()
                        } else {
                            format!("{} more candidate(s) requested", jobs.len())
                        });
                    }
                    OutState::Missing => {
                        status = Status::Missing;
                        materialize = true;
                        reasons.push(format!("{} is missing", l.output.path));
                        let sha = &l.output.check.sha256;
                        let cached = ws.state().candidates.iter().any(|c| {
                            c.fingerprint == p.fingerprint
                                && &c.check.sha256 == sha
                                && blob_present(&ws.root, c)
                        });
                        if l.approved && !cached {
                            blocked(
                                &mut status,
                                &mut reasons,
                                "the approved image is missing and not in the candidate cache; \
                                 restore the file or select a new candidate"
                                    .into(),
                            );
                        }
                        if cached {
                            // Restore from the cache; only extra candidates need jobs.
                            jobs.retain(|j| {
                                !l.candidates
                                    .iter()
                                    .any(|c| c.index == j.index && &c.sha256 == sha)
                            });
                        } else if status != Status::Blocked {
                            let index = l
                                .candidates
                                .iter()
                                .find(|c| &c.sha256 == sha)
                                .map_or(0, |c| c.index);
                            if !jobs.iter().any(|j| j.index == index) {
                                let take = ws
                                    .state()
                                    .latest_take(&p.fingerprint, index)
                                    .map_or(0, |t| t + 1);
                                jobs.push(PlannedJob {
                                    index,
                                    take,
                                    key: candidate_key(&p.fingerprint, index, take),
                                });
                            }
                        }
                    }
                    OutState::Modified => {
                        status = Status::Unchanged;
                        blocked(
                            &mut status,
                            &mut reasons,
                            format!(
                                "{} was changed outside imgen; it will not be overwritten \
                                 (move or delete it to rebuild)",
                                l.output.path
                            ),
                        );
                    }
                }
            } else {
                status = Status::Update;
                let diff = l.inputs.diff(&p.inputs);
                reasons.extend(if diff.is_empty() {
                    vec!["inputs changed".to_string()]
                } else {
                    diff
                });
                if l.approved {
                    keep_approved = true;
                    reasons.push(
                        "the approved image is kept until a new candidate is selected".into(),
                    );
                } else {
                    materialize = true;
                    if matches!(out, OutState::Modified) {
                        blocked(
                            &mut status,
                            &mut reasons,
                            format!(
                                "{} was changed outside imgen; it will not be overwritten \
                                 (move or delete it to rebuild)",
                                l.output.path
                            ),
                        );
                    }
                }
            }
        }
    }
    if status == Status::Blocked {
        jobs.clear();
        materialize = false;
        keep_approved = false;
    }
    for j in &jobs {
        if let Some(rec) = ws.state().job(&j.key) {
            if rec.unclear {
                reasons.push(format!(
                    "candidate {}: provider state unknown, not repeated automatically",
                    j.index
                ));
            } else if rec.state == JobState::Failed {
                reasons.push(format!(
                    "candidate {}: {} attempt(s) failed so far",
                    j.index, rec.attempts
                ));
            } else if matches!(rec.state, JobState::Queued | JobState::Running) {
                reasons.push(format!("candidate {}: unfinished job is resumed", j.index));
            }
        }
    }
    PlanEntry {
        scene: id,
        status,
        reasons,
        fingerprint: Some(p.fingerprint.clone()),
        output: Some(p.output_path.clone()),
        estimate: estimate(Some(p), jobs.len(), info, opts),
        route: p.route.clone(),
        jobs,
        materialize,
        keep_approved,
    }
}
